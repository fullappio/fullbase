// Server Users proof.
//
// Exercises the admin/server Users surface over the real Worker bundle:
//   - create / list / get / update / delete, labels, prefs, status, verification
//   - hashed password creation for every historical algorithm and email login
//   - password rotation, history, personal-data checks, session and challenge invalidation
//   - email and phone updates, uniqueness, targets and pending-token/invite cleanup
//   - blocked-user refusal, MFA requirement, admin MFA update/authenticator/recovery codes
//   - passkey administration (list/get/update/delete), with no fabricated admin create route
//   - impersonation capability, credential redaction and project isolation
//   - sessions, memberships, targets, JWTs, tokens, identities, audit rows and delete cascades
//   - owner decisions 2 and 3 (P-01/P-02, docs/product-decisions.md): a project
//     key reads the stored verifier, algorithm and hash options and the sealed
//     third-party OAuth tokens, as the reference's credential rules send them
//     (src/Appwrite/Utopia/Response.php:680-682, app/controllers/shared/api.php:366-394);
//     an impersonating actor gets the redacted defaults
//   - privacy findings P-05/P-14: no targets in event payloads, push identifiers
//     masked, old e-mail ownership released on change, and Cache-Control:
//     private, no-store on every sensitive response
//
// Run after building the Worker and applying the migrations in a fresh local state:
//
//   cd crates/fullboard/worker
//   CARGO_TARGET_DIR=/tmp/opencode/fullboard-users-target \
//     RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   node crates/fullboard/migration/fixtures/users-admin-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-users-state
//
// The proof owns its D1 directory and removes it before every run.

import assert from "node:assert/strict";
import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node users-admin-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const secret = "synthetic-users-admin-key";
const project = "users-proof-a";
const otherProject = "users-proof-b";
const policyProject = "users-proof-policy";
const writeKey = "standard_synthetic_users_write";
const readKey = "standard_synthetic_users_read";
const otherWriteKey = "standard_synthetic_users_other_write";
const policyWriteKey = "standard_synthetic_users_policy_write";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "users-admin-proof:" + scenario, status: "passed" });

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const query = (value) => "queries%5B%5D=" + encodeURIComponent(JSON.stringify(value));
const iso = (ms) => new Date(ms).toISOString();

// The auth-secrets envelope, implemented independently as in auth-secrets-proof.mjs:
// AES-256-GCM under sha256("appwrite cloudflare auth storage v1\0" + key), bound to
// [project, user, purpose, record].
function seal({ project: owner, user, purpose, record, value }) {
  const key = createHash("sha256")
    .update(Buffer.concat([Buffer.from("appwrite cloudflare auth storage v1\0"), Buffer.from(secret)]))
    .digest();
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", key, nonce);
  cipher.setAAD(Buffer.from(JSON.stringify([owner, user, purpose, record])));
  const data = Buffer.concat([cipher.update(value, "utf8"), cipher.final(), cipher.getAuthTag()]);
  return JSON.stringify({ version: 1, nonce: nonce.toString("base64"), data: data.toString("base64") });
}

// Reference: Users/Http/Users/Sessions/Create.php returns `Store::encode()` of
// `{id: userId, secret}`, which the client presents unchanged as its session.
function serverCredential(session, userId) {
  const store = JSON.parse(Buffer.from(session.secret, "base64").toString("utf8"));
  assert.deepEqual(Object.keys(store), ["id", "secret"], "server session secret is the encoded store");
  assert.equal(store.id, userId, "server session store carries the user ID");
  assert.match(store.secret, /^[0-9a-f]{256}$/, "server session store carries the raw secret");
  return session.secret;
}

function sqliteFile(root) {
  const found = [];
  const visit = (directory) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const path = resolve(directory, entry.name);
      if (entry.isDirectory()) visit(path);
      else if (entry.isFile() && entry.name.endsWith(".sqlite")) found.push(path);
    }
  };
  visit(root);
  return (
    found.find((path) => path.includes("/d1/") && !path.endsWith("metadata.sqlite")) ||
    found.find((path) => path.includes("/d1/")) ||
    found[0] ||
    null
  );
}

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
    queueProducers: { EVENTS: "users-admin-events" },
    queueConsumers: { "users-admin-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: secret,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_OLDEST: "1",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

try {
  const probe = await runtime.getD1Database("PLATFORM");
  await probe.prepare("SELECT 1 AS one").first();
  const file = sqliteFile(resolve(dataDirectory));
  assert.ok(file, "Miniflare created a D1 sqlite database");
  const local = new DatabaseSync(file);
  local.exec("PRAGMA foreign_keys=ON;");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    try {
      local.exec(readFileSync(resolve(migrations, file), "utf8"));
    } catch (error) {
      throw new Error(`${file}: ${error}`);
    }
  }
  local.close();
  const db = await runtime.getD1Database("PLATFORM");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const scalar = async (sql, ...values) => stmt(sql, ...values).first();
  const count = async (table, user, scope = project) =>
    Number((await scalar(`SELECT count(*) AS total FROM ${table} WHERE project_id = ? AND user_id = ?`, scope, user)).total);

  async function request(targetProject, key, path, { method = "GET", body, headers = {} } = {}) {
    const merged = { "x-appwrite-project": targetProject, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    return {
      status: response.status,
      body: text ? JSON.parse(text) : null,
      text,
      cacheControl: response.headers.get("cache-control"),
    };
  }

  const sensitive = (result, label) =>
    assert.equal(result.cacheControl, "private, no-store", "Cache-Control for " + label);
  const storedCredentials = async (user, label, scope) => {
    const row = await scalar(
      "SELECT password_hash AS hash, password_algorithm AS algorithm, password_options AS options, password_changed_at_ms AS changed FROM platform_users WHERE project_id=? AND id=?",
      scope,
      user.$id,
    );
    assert.ok(row, label + " stored user");
    // `password => null` for an account that never had one is sent as `null`
    // before any credential rule (`isset()`, Response.php:620-623).
    return { ...row, never: row.hash === null && row.changed === null };
  };
  // Owner decision 2 (P-01): a project key reads the stored credential fields
  // (Response.php:680-682; shared/api.php:388-394 exempts every non-OAuth2 key).
  const credentialUser = async (user, label, scope = project) => {
    const row = await storedCredentials(user, label, scope);
    assert.equal(user.password, row.never ? null : (row.hash ?? ""), label + " password");
    assert.equal(user.hash, row.algorithm, label + " hash");
    assert.deepEqual(user.hashOptions, row.options === "{}" ? [] : JSON.parse(row.options), label + " hashOptions");
    if (row.algorithm !== "sha" && row.options !== "{}") {
      assert.equal(user.hashOptions.type, row.algorithm, label + " hashOptions type");
    }
  };
  // Impersonation sends the credential rule defaults (Response.php:680-682).
  const redactedUser = async (user, label, scope = project) => {
    const row = await storedCredentials(user, label, scope);
    assert.equal(user.password, row.never ? null : "", label + " password");
    assert.equal(user.hash, "", label + " hash");
    assert.deepEqual(user.hashOptions, [], label + " hashOptions");
  };
  const noVerifierMaterial = (result, label) => {
    for (const marker of ["$argon2", "$2a$", "$2b$", "$2y$", "$P$", "$H$", "$scrypt$"]) {
      assert.ok(!result.text.includes(marker), label + " leaks " + marker);
    }
  };

  async function login(targetProject, email, password) {
    return request(targetProject, undefined, "/v1/account/sessions/email", {
      method: "POST",
      headers: { Origin: "http://localhost" },
      body: { email, password },
    });
  }

  // 1. Projects, keys and the first user: create / list / get / update.
  await db.batch([
    stmt("INSERT INTO platform_projects(id) VALUES(?)", project),
    stmt("INSERT INTO platform_projects(id) VALUES(?)", otherProject),
    stmt("INSERT INTO platform_projects(id) VALUES(?)", policyProject),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      project,
      sha256(writeKey),
      JSON.stringify(["users.read", "users.write", "sessions.read", "sessions.write"]),
    ),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      project,
      sha256(readKey),
      JSON.stringify(["users.read"]),
    ),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      otherProject,
      sha256(otherWriteKey),
      JSON.stringify(["users.read", "users.write", "sessions.read", "sessions.write"]),
    ),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      policyProject,
      sha256(policyWriteKey),
      JSON.stringify(["users.read", "users.write"]),
    ),
  ]);

  const created = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-user",
      email: "Proof.User@Example.COM",
      phone: "+16175551212",
      password: "Synthetic-pass-1234",
      name: "Proof User",
    },
  });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  assert.equal(created.body.$id, "proof-user");
  assert.equal(created.body.email, "proof.user@example.com");
  assert.equal(created.body.phone, "+16175551212");
  assert.equal(created.body.name, "Proof User");
  assert.equal(created.body.status, true);
  assert.deepEqual(created.body.labels, []);
  await credentialUser(created.body, "create");
  sensitive(created, "create");
  assert.equal(created.body.targets.length, 2);
  assert.equal(created.body.emailVerification, false);
  assert.equal(created.body.phoneVerification, false);
  assert.equal(created.body.impersonator, false);
  assert.ok("passwordPwned" in created.body);
  assert.equal(created.body.emailCanonical, "proof.user@example.com");
  const emailTarget = created.body.targets.find((target) => target.providerType === "email");
  const phoneTarget = created.body.targets.find((target) => target.providerType === "sms");
  assert.ok(emailTarget && phoneTarget);

  let response = await request(project, writeKey, "/v1/users/proof-user");
  assert.equal(response.status, 200);
  await credentialUser(response.body, "get");
  sensitive(response, "get");

  response = await request(project, writeKey, "/v1/users?search=Proof%20User");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 1);
  assert.equal(response.body.users[0].$id, "proof-user");
  await credentialUser(response.body.users[0], "list");
  sensitive(response, "list");

  response = await request(
    project,
    writeKey,
    "/v1/users?" +
      query({ method: "equal", attribute: "status", values: [true] }) +
      "&" +
      query({ method: "limit", values: [1] }) +
      "&total=false",
  );
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 0);
  assert.equal(response.body.users.length, 1);

  response = await request(project, writeKey, "/v1/users/proof-user/name", {
    method: "PATCH",
    body: { name: "Renamed Proof" },
  });
  assert.equal(response.status, 200);
  assert.equal(response.body.name, "Renamed Proof");
  await credentialUser(response.body, "name");
  sensitive(response, "name");

  response = await request(project, writeKey, "/v1/users/proof-user/labels", {
    method: "PUT",
    body: { labels: ["vip", "vip", "pro"] },
  });
  assert.equal(response.status, 200);
  assert.deepEqual(response.body.labels, ["vip", "pro"]);
  await credentialUser(response.body, "labels");
  sensitive(response, "labels");

  response = await request(project, writeKey, "/v1/users/proof-user/prefs", {
    method: "PATCH",
    body: { prefs: { language: "fr", notifications: { email: false } } },
  });
  assert.equal(response.status, 200);
  assert.deepEqual(response.body, { language: "fr", notifications: { email: false } });
  sensitive(response, "prefs update");
  response = await request(project, writeKey, "/v1/users/proof-user/prefs");
  assert.equal(response.status, 200);
  assert.deepEqual(response.body, { language: "fr", notifications: { email: false } });
  sensitive(response, "prefs get");

  for (const [path, body, field] of [
    ["verification", { emailVerification: true }, "emailVerification"],
    ["verification/phone", { phoneVerification: true }, "phoneVerification"],
    ["impersonator", { impersonator: true }, "impersonator"],
  ]) {
    response = await request(project, writeKey, `/v1/users/proof-user/${path}`, { method: "PATCH", body });
    assert.equal(response.status, 200, path + ": " + JSON.stringify(response.body));
    assert.equal(response.body[field], true, path);
    await credentialUser(response.body, path);
    sensitive(response, path);
  }
  passed("create_list_get_update");

  // 2. Every historical password algorithm, then sign in with the original plaintext.
  const hashes = [
    {
      id: "hash-md5",
      path: "md5",
      password: "144fa7eaa4904e8ee120651997f70dcc",
      hash: "md5",
      options: { type: "md5" },
    },
    {
      id: "hash-bcrypt",
      path: "bcrypt",
      password: "$2a$15$xX/myGbFU.ZSKHSi6EHdBOySTdYm8QxBLXmOPHrYMwV0mHRBBSBOq",
      hash: "bcrypt",
      options: { type: "bcrypt", cost: 8 },
    },
    {
      id: "hash-argon2",
      path: "argon2",
      password: "$argon2i$v=19$m=20,t=3,p=2$YXBwd3JpdGU$A/54i238ed09ZR4NwlACU5XnkjNBZU9QeOEuhjLiexI",
      hash: "argon2",
      options: { type: "argon2", memory_cost: 65536, time_cost: 4, threads: 3 },
    },
    {
      id: "hash-argon2id",
      path: "argon2",
      password:
        "$argon2id$v=19$m=65536,t=4,p=3$azFVSGhPaXVBYnZMblNRaw$Pzm3TowCIbab0S5GL2id3OhZMexfFvutVSDoZ8D/Z8o",
      hash: "argon2",
      options: { type: "argon2", memory_cost: 65536, time_cost: 4, threads: 3 },
    },
    {
      id: "hash-sha",
      path: "sha",
      password:
        "4243da0a694e8a2f727c8060fe0507c8fa01ca68146c76d2c190805b638c20c6bf6ba04e21f11ae138785d0bff63c416e6f87badbffad37f6dee50094cc38c70",
      hash: "sha",
      options: { version: "sha512" },
      extra: { passwordVersion: "sha512" },
    },
    {
      id: "hash-scrypt",
      path: "scrypt",
      password:
        "3fdef49701bc4cfaacd551fe017283513284b4731e6945c263246ef948d3cf63b5d269c31fd697246085111a428245e24a4ddc6b64c687bc60a8910dbafc1d5b",
      hash: "scrypt",
      options: { type: "scrypt", costCpu: 16384, costMemory: 13, costParallel: 2, length: 64, salt: "appwrite" },
      extra: { passwordSalt: "appwrite", passwordCpu: 16384, passwordMemory: 13, passwordParallel: 2, passwordLength: 64 },
    },
    {
      id: "hash-phpass",
      path: "phpass",
      password: "$P$Br387rwferoKN7uwHZqNMu98q3U8RO.",
      hash: "phpass",
      options: { type: "phpass", iteration_count_log2: 8, portable_hashes: false },
    },
    {
      id: "hash-scrypt-modified",
      path: "scrypt-modified",
      password: "UlM7JiXRcQhzAGlaonpSqNSLIz475WMddOgLjej5De9vxTy48K6WtqlEzrRFeK4t0COfMhWCb8wuMHgxOFCHFQ==",
      hash: "scryptMod",
      options: {
        type: "scryptMod",
        salt: "UxLMreBr6tYyjQ==",
        saltSeparator: "Bw==",
        signerKey: "XyEKE9RcTDeLEsL/RjwPDBv/RqDl8fb3gpYEOQaPihbxf1ZAtSOHCjuAAa7Q3oHpCYhXSN9tizHgVOwn6krflQ==",
      },
      extra: {
        passwordSalt: "UxLMreBr6tYyjQ==",
        passwordSaltSeparator: "Bw==",
        passwordSignerKey: "XyEKE9RcTDeLEsL/RjwPDBv/RqDl8fb3gpYEOQaPihbxf1ZAtSOHCjuAAa7Q3oHpCYhXSN9tizHgVOwn6krflQ==",
      },
    },
  ];
  // Each hash constructor stores `type` first, except Sha's
  // (crates/extension/src/auth/hashes.rs:200-203, 288, 354-357, 430-433, 535-540, 725-728, 960-963);
  // PHPass's `random_state` is a process seed the Worker never stores.
  for (const fixture of hashes) {
    response = await request(project, writeKey, `/v1/users/${fixture.path}`, {
      method: "POST",
      body: {
        userId: fixture.id,
        email: `${fixture.id}@example.com`,
        password: fixture.password,
        name: fixture.id,
        ...fixture.extra,
      },
    });
    assert.equal(response.status, 201, fixture.path + ": " + JSON.stringify(response.body));
    await credentialUser(response.body, fixture.path);
    sensitive(response, fixture.path);
    const stored = await scalar(
      "SELECT password_hash AS hash, password_algorithm AS algorithm, password_options AS options FROM platform_users WHERE project_id=? AND id=?",
      project,
      fixture.id,
    );
    assert.equal(stored.algorithm, fixture.hash, fixture.path + " algorithm");
    assert.ok(stored.hash.length > 0, fixture.path + " hash stored");
    assert.deepEqual(JSON.parse(stored.options), fixture.options, fixture.path + " options");
    response = await request(project, writeKey, `/v1/users/${fixture.id}`);
    assert.equal(response.status, 200);
    await credentialUser(response.body, fixture.id);
    const session = await login(project, `${fixture.id}@example.com`, "appwrite");
    assert.equal(session.status, 201, fixture.id + " login: " + JSON.stringify(session.body));
    assert.equal(session.body.userId, fixture.id);
  }
  response = await request(project, writeKey, "/v1/users/hash-scrypt-modified");
  await credentialUser(response.body, "scrypt-modified upgrade");
  const upgraded = await scalar(
    "SELECT password_hash AS hash, password_algorithm AS algorithm FROM platform_users WHERE project_id=? AND id=?",
    project,
    "hash-scrypt-modified",
  );
  assert.equal(upgraded.algorithm, "argon2");
  assert.match(upgraded.hash, /^\$argon2id\$v=19\$m=7168,t=5,p=1\$/);
  assert.equal((await login(project, "hash-scrypt-modified@example.com", "appwrite")).status, 201);
  passed("password_algorithms");

  // 3. Password rotation, history and personal data, with session/challenge invalidation.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-password",
      email: "proof-password@example.com",
      password: "Synthetic-pass-1234",
      name: "Proof Password",
    },
  });
  assert.equal(response.status, 201);
  const passwordSession = await request(project, writeKey, "/v1/users/proof-password/sessions", { method: "POST" });
  assert.equal(passwordSession.status, 201);
  const now = Date.now();
  await db.batch([
    stmt(
      "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms) VALUES(?,?,?,?,?,?)",
      project,
      "proof-password",
      "proof-password-challenge",
      "totp",
      now,
      now + 600000,
    ),
  ]);
  response = await request(project, writeKey, "/v1/users/proof-password/password", {
    method: "PATCH",
    body: { password: "Second-pass-5678" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  await credentialUser(response.body, "password rotation");
  sensitive(response, "password rotation");
  const rotated = await scalar(
    "SELECT password_hash AS hash, password_algorithm AS algorithm FROM platform_users WHERE project_id=? AND id=?",
    project,
    "proof-password",
  );
  assert.equal(rotated.algorithm, "argon2");
  assert.match(rotated.hash, /^\$argon2id\$v=19\$m=7168,t=5,p=1\$/);
  assert.equal(await count("platform_sessions", "proof-password"), 0);
  assert.equal(await count("platform_mfa_challenges", "proof-password"), 0);
  response = await request(project, undefined, "/v1/account", {
    headers: { "x-appwrite-session": serverCredential(passwordSession.body, "proof-password") },
  });
  assert.equal(response.status, 401);
  assert.equal((await login(project, "proof-password@example.com", "Synthetic-pass-1234")).status, 401);
  assert.equal((await login(project, "proof-password@example.com", "Second-pass-5678")).status, 201);
  response = await request(project, writeKey, "/v1/users/proof-password/password", {
    method: "PATCH",
    body: { password: "" },
  });
  assert.equal(response.status, 200);
  await credentialUser(response.body, "password cleared");
  sensitive(response, "password cleared");
  const cleared = await scalar(
    "SELECT password_hash AS hash FROM platform_users WHERE project_id=? AND id=?",
    project,
    "proof-password",
  );
  assert.equal(cleared.hash, null);
  assert.equal((await login(project, "proof-password@example.com", "Second-pass-5678")).status, 401);

  await stmt(
    "UPDATE platform_projects SET auth_policy = ? WHERE id = ?",
    JSON.stringify({
      passwordHistory: 2,
      personalDataCheck: true,
      mfaFactors: { totp: true, email: true, phone: true, custom: true },
    }),
    policyProject,
  ).run();
  response = await request(policyProject, policyWriteKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "policy-user",
      email: "policy@example.com",
      password: "Personal-policy9",
      name: "Policy Person",
    },
  });
  assert.equal(response.status, 400, JSON.stringify(response.body));
  assert.equal(response.body.type, "password_personal_data");
  response = await request(policyProject, policyWriteKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "policy-user",
      email: "policy@example.com",
      password: "Unrelated-pass-111",
      name: "Policy Person",
    },
  });
  assert.equal(response.status, 201, JSON.stringify(response.body));
  await credentialUser(response.body, "policy create", policyProject);
  sensitive(response, "policy create");
  response = await request(policyProject, policyWriteKey, "/v1/users/policy-user/password", {
    method: "PATCH",
    body: { password: "policy@example" },
  });
  assert.equal(response.status, 400);
  assert.equal(response.body.type, "password_personal_data");
  for (const password of ["First-pass-111", "Second-pass-222"]) {
    response = await request(policyProject, policyWriteKey, "/v1/users/policy-user/password", {
      method: "PATCH",
      body: { password },
    });
    assert.equal(response.status, 200, JSON.stringify(response.body));
    await credentialUser(response.body, "policy password", policyProject);
    sensitive(response, "policy password");
  }
  response = await request(policyProject, policyWriteKey, "/v1/users/policy-user/password", {
    method: "PATCH",
    body: { password: "First-pass-111" },
  });
  assert.equal(response.status, 400);
  assert.equal(response.body.type, "user_password_recently_used");
  passed("password_rotation_history_invalidation");

  // 4. Email and phone updates: uniqueness, targets, pending tokens/invites/challenges.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-contact",
      email: "proof-contact@example.com",
      phone: "+16175551213",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-contact-other",
      email: "proof-contact-other@example.com",
      phone: "+16175551214",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  const contactTargets = (await request(project, writeKey, "/v1/users/proof-contact")).body.targets;
  const contactEmailTarget = contactTargets.find((target) => target.providerType === "email");
  const contactPhoneTarget = contactTargets.find((target) => target.providerType === "sms");

  await db.batch([
    stmt(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      project,
      "proof-team",
      "Proof Team",
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,invite_digest) VALUES(?,?,?,?,?,0,?,?,?,?)",
      project,
      "proof-invite",
      "proof-team",
      "proof-contact",
      "[]",
      stamp,
      stamp,
      stamp,
      "a".repeat(64),
    ),
    stmt(
      "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response) VALUES(?,?,?,?,?,?,?,?)",
      project,
      "proof-contact",
      "proof-recovery-token",
      "recovery",
      "b".repeat(64),
      "proof-contact@example.com",
      now + 600000,
      "{}",
    ),
    stmt(
      "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms) VALUES(?,?,?,?,?,?)",
      project,
      "proof-contact",
      "proof-contact-email-challenge",
      "email",
      now,
      now + 600000,
    ),
    stmt(
      "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms) VALUES(?,?,?,?,?,?)",
      project,
      "proof-contact",
      "proof-contact-phone-challenge",
      "phone",
      now,
      now + 600000,
    ),
  ]);
  response = await request(project, writeKey, "/v1/users/proof-contact/email", {
    method: "PATCH",
    body: { email: "proof-contact-new@example.com" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.email, "proof-contact-new@example.com");
  assert.equal(response.body.emailVerification, false);
  await credentialUser(response.body, "email update");
  sensitive(response, "email update");
  const updatedEmailTarget = response.body.targets.find((target) => target.$id === contactEmailTarget.$id);
  assert.equal(updatedEmailTarget.identifier, "proof-contact-new@example.com");
  assert.equal(await count("platform_account_tokens", "proof-contact"), 0);
  assert.equal(
    Number(
      (
        await scalar(
          "SELECT count(*) AS total FROM platform_mfa_challenges WHERE project_id=? AND user_id=? AND factor='email'",
          project,
          "proof-contact",
        )
      ).total,
    ),
    0,
  );
  assert.equal(
    Number((await scalar("SELECT count(*) AS total FROM platform_mfa_challenges WHERE project_id=? AND user_id=? AND factor='phone'", project, "proof-contact")).total),
    1,
  );
  assert.equal((await scalar("SELECT invite_digest AS digest FROM platform_memberships WHERE project_id=? AND id=?", project, "proof-invite")).digest, null);

  await db.batch([
    stmt(
      "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response) VALUES(?,?,?,?,?,?,?,?)",
      project,
      "proof-contact",
      "proof-phone-token",
      "verificationOtp",
      "c".repeat(64),
      "+16175551213",
      now + 600000,
      "{}",
    ),
  ]);
  response = await request(project, writeKey, "/v1/users/proof-contact/phone", {
    method: "PATCH",
    body: { number: "+16175551215" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.phone, "+16175551215");
  assert.equal(response.body.phoneVerification, false);
  await credentialUser(response.body, "phone update");
  sensitive(response, "phone update");
  const updatedPhoneTarget = response.body.targets.find((target) => target.$id === contactPhoneTarget.$id);
  assert.equal(updatedPhoneTarget.identifier, "+16175551215");
  assert.equal(await count("platform_account_tokens", "proof-contact"), 0);
  assert.equal(
    Number((await scalar("SELECT count(*) AS total FROM platform_mfa_challenges WHERE project_id=? AND user_id=?", project, "proof-contact")).total),
    0,
  );

  response = await request(project, writeKey, "/v1/users/proof-contact/email", {
    method: "PATCH",
    body: { email: "proof-contact-other@example.com" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_target_already_exists");
  response = await request(project, writeKey, "/v1/users/proof-contact/phone", {
    method: "PATCH",
    body: { number: "+16175551214" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_target_already_exists");

  await stmt(
    "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
    project,
    "proof-identity-conflict",
    "proof-contact-other",
    "github",
    "proof-identity-uid",
    "identity-taken@example.com",
    "{}",
  ).run();
  response = await request(project, writeKey, "/v1/users/proof-contact/email", {
    method: "PATCH",
    body: { email: "identity-taken@example.com" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_email_already_exists");

  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: { userId: "duplicate-email", email: "proof-contact-other@example.com", password: "Synthetic-pass-1234" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_already_exists");
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: { userId: "duplicate-phone", phone: "+16175551214", password: "Synthetic-pass-1234" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_already_exists");
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: { userId: "identity-email", email: "identity-taken@example.com", password: "Synthetic-pass-1234" },
  });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_email_already_exists");
  passed("email_phone_uniqueness_cleanup");

  // 5. Blocked-user refusal and session enforcement.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-blocked",
      email: "proof-blocked@example.com",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  const blockedSession = await request(project, writeKey, "/v1/users/proof-blocked/sessions", { method: "POST" });
  assert.equal(blockedSession.status, 201);
  const blockedCredential = serverCredential(blockedSession.body, "proof-blocked");
  response = await request(project, writeKey, "/v1/users/proof-blocked/status", {
    method: "PATCH",
    body: { status: false },
  });
  assert.equal(response.status, 200);
  assert.equal(response.body.status, false);
  response = await login(project, "proof-blocked@example.com", "Synthetic-pass-1234");
  assert.equal(response.status, 403);
  assert.equal(response.body.type, "user_blocked");
  response = await request(project, undefined, "/v1/account", {
    headers: { "x-appwrite-session": blockedCredential },
  });
  assert.equal(response.status, 403);
  assert.equal(response.body.type, "user_blocked");
  response = await request(project, writeKey, "/v1/users/proof-blocked/status", {
    method: "PATCH",
    body: { status: true },
  });
  assert.equal(response.status, 200);
  assert.equal((await login(project, "proof-blocked@example.com", "Synthetic-pass-1234")).status, 201);
  assert.equal(
    (
      await request(project, undefined, "/v1/account", {
        headers: { "x-appwrite-session": blockedCredential },
      })
    ).status,
    200,
  );
  passed("blocked_refusal");

  // 6. Impersonation capability and credential redaction.
  for (const [id, email] of [
    ["proof-actor", "proof-actor@example.com"],
    ["proof-target", "proof-target@example.com"],
  ]) {
    response = await request(project, writeKey, "/v1/users", {
      method: "POST",
      body: { userId: id, email, password: "Synthetic-pass-1234", name: id },
    });
    assert.equal(response.status, 201);
  }
  response = await request(project, writeKey, "/v1/users/proof-actor/impersonator", {
    method: "PATCH",
    body: { impersonator: true },
  });
  assert.equal(response.status, 200);
  const actorSession = await request(project, writeKey, "/v1/users/proof-actor/sessions", { method: "POST" });
  assert.equal(actorSession.status, 201);
  const actorCredential = serverCredential(actorSession.body, "proof-actor");
  const actorHeaders = { "x-appwrite-session": actorCredential };

  response = await request(project, undefined, "/v1/users", { headers: actorHeaders });
  assert.equal(response.status, 200);
  assert.ok(response.body.users.some((user) => user.$id === "proof-target"));
  // The impersonator's discovery read hides every credential field
  // (app/controllers/shared/api.php:373-386).
  for (const user of response.body.users) {
    await redactedUser(user, "impersonator list " + user.$id);
  }
  noVerifierMaterial(response, "impersonator list");

  response = await request(project, undefined, "/v1/users/proof-target", { headers: actorHeaders });
  assert.equal(response.status, 200);
  await redactedUser(response.body, "impersonator get");
  assert.equal(response.body.password, "");
  noVerifierMaterial(response, "impersonator get");

  response = await request(project, writeKey, "/v1/users/proof-target");
  assert.equal(response.status, 200);
  await credentialUser(response.body, "write key get");

  response = await request(project, undefined, "/v1/users/proof-target/name", {
    method: "PATCH",
    headers: actorHeaders,
    body: { name: "Impersonated Write" },
  });
  assert.equal(response.status, 401);
  assert.equal(response.body.type, "general_unauthorized_scope");

  await request(project, writeKey, "/v1/users/proof-target/impersonator", {
    method: "PATCH",
    body: { impersonator: false },
  });
  const targetSession = await request(project, writeKey, "/v1/users/proof-target/sessions", { method: "POST" });
  response = await request(project, undefined, "/v1/users", {
    headers: { "x-appwrite-session": serverCredential(targetSession.body, "proof-target") },
  });
  assert.equal(response.status, 401);
  assert.equal(response.body.type, "general_unauthorized_scope");
  passed("impersonation");

  // 7. Project isolation.
  response = await request(otherProject, otherWriteKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-foreign",
      email: "proof-foreign@example.com",
      password: "Synthetic-pass-1234",
      name: "Foreign User",
    },
  });
  assert.equal(response.status, 201);
  response = await request(project, writeKey, "/v1/users/proof-foreign");
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_not_found");
  response = await request(project, writeKey, "/v1/users?search=proof-foreign@example.com");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 0);
  response = await request(otherProject, writeKey, "/v1/users/proof-user");
  assert.equal(response.status, 401);
  response = await request(otherProject, otherWriteKey, "/v1/users/proof-foreign");
  assert.equal(response.status, 200);
  assert.equal(response.body.email, "proof-foreign@example.com");
  passed("project_isolation");

  // 8. Sessions, memberships, targets, JWT, tokens, identities.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-resources",
      email: "proof-resources@example.com",
      phone: "+16175551216",
      password: "Synthetic-pass-1234",
      name: "Proof Resources",
    },
  });
  assert.equal(response.status, 201);
  await db.batch([
    stmt(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      project,
      "proof-resource-team",
      "Resource Team",
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
      project,
      "proof-resource-membership",
      "proof-resource-team",
      "proof-resources",
      '["owner"]',
      stamp,
      stamp,
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
      project,
      "proof-resource-identity",
      "proof-resources",
      "github",
      "proof-resource-uid",
      "proof-resources@example.com",
      "{}",
    ),
  ]);
  const resourceSession = await request(project, writeKey, "/v1/users/proof-resources/sessions", { method: "POST" });
  assert.equal(resourceSession.status, 201);
  sensitive(resourceSession, "admin session create");
  response = await request(project, writeKey, "/v1/users/proof-resources/sessions");
  assert.equal(response.status, 200);
  assert.ok(response.body.total >= 1);
  for (const item of response.body.sessions) {
    assert.equal(item.providerAccessToken, "");
    assert.equal(item.providerRefreshToken, "");
  }
  sensitive(response, "admin session list");
  response = await request(project, writeKey, "/v1/users/proof-resources/memberships");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 1);
  assert.equal(response.body.memberships[0].teamId, "proof-resource-team");
  response = await request(project, writeKey, "/v1/users/proof-resources/targets");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 2);
  assert.ok(response.body.targets.some((target) => target.identifier === "proof-resources@example.com"));
  response = await request(project, writeKey, "/v1/users/proof-resources/jwts", {
    method: "POST",
    body: { sessionId: "recent()", duration: 900 },
  });
  assert.equal(response.status, 201, JSON.stringify(response.body));
  assert.ok(response.body.jwt);
  const jwt = response.body.jwt;
  response = await request(project, undefined, "/v1/users/proof-resources", { headers: { "x-appwrite-jwt": jwt } });
  assert.equal(response.status, 401);
  response = await request(project, undefined, "/v1/account", { headers: { "x-appwrite-jwt": jwt } });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.$id, "proof-resources");
  response = await request(project, writeKey, "/v1/users/proof-resources/tokens", { method: "POST" });
  assert.equal(response.status, 201);
  assert.equal(response.body.secret.length, 6);
  response = await request(
    project,
    writeKey,
    "/v1/users/identities?" + query({ method: "equal", attribute: "userId", values: ["proof-resources"] }),
  );
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.total, 1);
  assert.equal(response.body.identities[0].provider, "github");
  assert.equal(response.body.identities[0].providerAccessToken, "");
  assert.equal(response.body.identities[0].providerRefreshToken, "");
  assert.equal(response.body.identities[0].providerIdToken, "");
  sensitive(response, "admin identity list");
  response = await request(project, writeKey, "/v1/users/identities/proof-resource-identity", { method: "DELETE" });
  assert.equal(response.status, 204);
  sensitive(response, "admin identity delete");
  response = await request(project, writeKey, "/v1/users/identities/proof-resource-identity", { method: "DELETE" });
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_identity_not_found");
  passed("resources_sessions_targets_memberships_jwt_tokens_identities");

  // 9. MFA update, recovery codes and authenticator removal.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-mfa",
      email: "proof-mfa@example.com",
      phone: "+16175551218",
      password: "Synthetic-pass-1234",
      name: "Proof MFA",
    },
  });
  assert.equal(response.status, 201);
  await credentialUser(response.body, "mfa user create");
  sensitive(response, "mfa user create");
  await request(project, writeKey, "/v1/users/proof-mfa/verification", {
    method: "PATCH",
    body: { emailVerification: true },
  });
  await request(project, writeKey, "/v1/users/proof-mfa/verification/phone", {
    method: "PATCH",
    body: { phoneVerification: true },
  });
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa", { method: "PATCH", body: { mfa: true } });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.mfa, true);
  await credentialUser(response.body, "mfa update");
  sensitive(response, "mfa update");
  const mfaSession = await request(project, writeKey, "/v1/users/proof-mfa/sessions", { method: "POST" });
  assert.equal(mfaSession.status, 201);
  const mfaCredential = serverCredential(mfaSession.body, "proof-mfa");
  response = await request(project, undefined, "/v1/account", {
    headers: { "x-appwrite-session": mfaCredential },
  });
  assert.equal(response.status, 401);
  assert.equal(response.body.type, "user_more_factors_required");

  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/factors");
  assert.equal(response.status, 200);
  assert.deepEqual(Object.keys(response.body).sort(), ["custom", "email", "phone", "recoveryCode", "totp"]);
  assert.equal(response.body.email, true);
  assert.equal(response.body.phone, true);
  assert.equal(response.body.totp, false);
  assert.equal(response.body.custom, false);
  assert.equal(response.body.recoveryCode, false);
  sensitive(response, "mfa factors");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/recovery-codes");
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_recovery_codes_not_found");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/recovery-codes", { method: "PATCH" });
  assert.equal(response.status, 201, JSON.stringify(response.body));
  assert.equal(response.body.recoveryCodes.length, 6);
  assert.ok(response.body.recoveryCodes.every((code) => /^[0-9a-f]{10}$/.test(code)));
  sensitive(response, "mfa recovery create");
  const recoveryCodes = response.body.recoveryCodes;
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/recovery-codes");
  assert.equal(response.status, 200);
  assert.deepEqual(response.body.recoveryCodes, recoveryCodes);
  sensitive(response, "mfa recovery read");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/recovery-codes", { method: "PATCH" });
  assert.equal(response.status, 409);
  assert.equal(response.body.type, "user_recovery_codes_already_exists");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/recovery-codes", { method: "PUT" });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.notDeepEqual(response.body.recoveryCodes, recoveryCodes);
  sensitive(response, "mfa recovery rotate");
  // The reference generation event marks recoveryCodes sensitive; the outbox
  // must not copy the plaintext codes to webhooks or functions.
  const recoveryEvent = await scalar(
    "SELECT payload FROM platform_outbox WHERE project_id=? AND event='users.proof-mfa.update.mfa.recovery-codes' ORDER BY id DESC LIMIT 1",
    project,
  );
  assert.ok(recoveryEvent, "recovery rotation event exists");
  assert.ok(!recoveryEvent.payload.includes(recoveryCodes[0]), "recovery event does not leak codes");
  assert.deepEqual(JSON.parse(recoveryEvent.payload), { recoveryCodes: [] });
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/factors");
  assert.equal(response.body.recoveryCode, true);

  await stmt(
    "UPDATE platform_mfa SET totp_id = ?, totp_secret = ?, totp_verified = 1, totp_step = 0 WHERE project_id = ? AND user_id = ?",
    "proof-totp",
    JSON.stringify({ sealed: "proof" }),
    project,
    "proof-mfa",
  ).run();
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/factors");
  assert.equal(response.body.totp, true);
  for (const type of ["email", "phone", "custom", "recoveryCode"]) {
    response = await request(project, writeKey, `/v1/users/proof-mfa/mfa/authenticators/${type}`, {
      method: "DELETE",
    });
    assert.equal(response.status, 400, type);
    assert.equal(response.body.type, "general_argument_invalid", type);
  }
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/authenticators/totp", { method: "DELETE" });
  assert.equal(response.status, 204);
  sensitive(response, "mfa authenticator delete");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/authenticators/totp", { method: "DELETE" });
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_authenticator_not_found");
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa/factors");
  assert.equal(response.body.totp, false);

  response = await request(project, readKey, "/v1/users/proof-mfa/mfa/recovery-codes");
  assert.equal(response.status, 401);
  assert.equal(response.body.type, "general_unauthorized_scope");
  response = await request(project, readKey, "/v1/users/proof-mfa/mfa/factors");
  assert.equal(response.status, 200);
  response = await request(project, readKey, "/v1/users/proof-mfa/mfa", { method: "PATCH", body: { mfa: false } });
  assert.equal(response.status, 401);
  response = await request(project, writeKey, "/v1/users/missing-user/mfa", { method: "PATCH", body: {} });
  assert.equal(response.status, 400);
  response = await request(project, writeKey, "/v1/users/missing-user/mfa", {
    method: "PATCH",
    body: { mfa: "yes" },
  });
  assert.equal(response.status, 400);
  response = await request(project, writeKey, "/v1/users/missing-user/mfa", { method: "PATCH", body: { mfa: true } });
  assert.equal(response.status, 404);
  response = await request(project, writeKey, "/v1/users/proof-mfa/mfa", { method: "PATCH", body: { mfa: false } });
  assert.equal(response.status, 200);
  response = await request(project, undefined, "/v1/account", {
    headers: { "x-appwrite-session": mfaCredential },
  });
  assert.equal(response.status, 200);
  passed("mfa_admin");

  // 9b. Every factor type the reference reports, including the opt-in custom one.
  response = await request(policyProject, policyWriteKey, "/v1/users/policy-user/mfa/factors");
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.deepEqual(Object.keys(response.body).sort(), ["custom", "email", "phone", "recoveryCode", "totp"]);
  assert.equal(response.body.custom, true);
  assert.equal(response.body.totp, false);
  assert.equal(response.body.email, false);
  assert.equal(response.body.phone, false);
  assert.equal(response.body.recoveryCode, false);
  sensitive(response, "custom factor list");
  passed("mfa_factor_matrix");

  // 10. Passkey administration. The reference has no admin create route; account self-service owns it.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-passkeys",
      email: "proof-passkeys@example.com",
      password: "Synthetic-pass-1234",
      name: "Proof Passkeys",
    },
  });
  assert.equal(response.status, 201);
  await db.batch([
    stmt(
      "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document) VALUES(?,?,?,?,?,?)",
      project,
      "proof-passkeys",
      "proof-passkey-verified",
      1,
      now,
      JSON.stringify({
        $createdAt: iso(now),
        $updatedAt: iso(now),
        name: "Proof Laptop",
        accessedAt: "",
        data: {},
      }),
    ),
    stmt(
      "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document) VALUES(?,?,?,?,?,?)",
      project,
      "proof-passkeys",
      "proof-passkey-unverified",
      0,
      now,
      JSON.stringify({ $createdAt: iso(now), $updatedAt: iso(now), name: "Pending", accessedAt: "", data: {} }),
    ),
    stmt(
      "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document) VALUES(?,?,?,?,?,?)",
      otherProject,
      "proof-foreign",
      "proof-foreign-passkey",
      1,
      now,
      JSON.stringify({ $createdAt: iso(now), $updatedAt: iso(now), name: "Foreign", accessedAt: "", data: {} }),
    ),
  ]);
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys");
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.total, 1);
  assert.equal(response.body.passkeys.length, 1);
  assert.equal(response.body.passkeys[0].$id, "proof-passkey-verified");
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys?total=false");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 0);
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified");
  assert.equal(response.status, 200);
  assert.equal(response.body.name, "Proof Laptop");
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-unverified");
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_passkey_not_found");
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys/proof-foreign-passkey");
  assert.equal(response.status, 404);
  response = await request(project, readKey, "/v1/users/missing-user/passkeys");
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_not_found");
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified", {
    method: "PATCH",
    body: { name: "Renamed Laptop" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.name, "Renamed Laptop");
  assert.ok(response.body.$updatedAt);
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-unverified", {
    method: "PATCH",
    body: { name: "Nope" },
  });
  assert.equal(response.status, 404);
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified", {
    method: "PATCH",
    body: {},
  });
  assert.equal(response.status, 400);
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified", {
    method: "PATCH",
    body: { name: "Read Key" },
  });
  assert.equal(response.status, 401);
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified", {
    method: "DELETE",
  });
  assert.equal(response.status, 401);
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-unverified", {
    method: "DELETE",
  });
  assert.equal(response.status, 204);
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys/proof-passkey-verified", {
    method: "DELETE",
  });
  assert.equal(response.status, 204);
  response = await request(project, readKey, "/v1/users/proof-passkeys/passkeys");
  assert.equal(response.body.total, 0);
  response = await request(project, writeKey, "/v1/users/proof-passkeys/passkeys", { method: "POST", body: {} });
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "general_route_not_found");
  passed("passkeys_admin");

  // 11. Delete cascades every user-owned row and records the audit event.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-delete",
      email: "proof-delete@example.com",
      phone: "+16175551217",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  const deleteSession = await request(project, writeKey, "/v1/users/proof-delete/sessions", { method: "POST" });
  assert.equal(deleteSession.status, 201);
  await request(project, writeKey, "/v1/users/proof-delete/tokens", { method: "POST" });
  await db.batch([
    stmt(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      project,
      "proof-delete-team",
      "Delete Team",
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
      project,
      "proof-delete-membership",
      "proof-delete-team",
      "proof-delete",
      "[]",
      stamp,
      stamp,
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
      project,
      "proof-delete-identity",
      "proof-delete",
      "github",
      "proof-delete-uid",
      "proof-delete@example.com",
      "{}",
    ),
    stmt(
      "INSERT INTO platform_legacy_identity_emails(project_id,user_id,email) VALUES(?,?,?)",
      project,
      "proof-delete",
      "proof-delete@example.com",
    ),
    stmt(
      "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document) VALUES(?,?,?,?,?,?)",
      project,
      "proof-delete",
      "proof-delete-passkey",
      1,
      now,
      JSON.stringify({ $createdAt: iso(now), $updatedAt: iso(now), name: "Delete", accessedAt: "", data: {} }),
    ),
    stmt(
      "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms) VALUES(?,?,?,?,?,?)",
      project,
      "proof-delete",
      "proof-delete-challenge",
      "totp",
      now,
      now + 600000,
    ),
  ]);
  assert.ok((await count("platform_sessions", "proof-delete")) > 0);
  assert.ok((await count("platform_account_tokens", "proof-delete")) > 0);
  const deletePush = "delete-secret-device-9876";
  await stmt(
    "UPDATE platform_users SET account_profile=json_set(account_profile,'$.targets', json_insert(coalesce(json_extract(account_profile,'$.targets'), json('[]')), '$[#]', json(?))) WHERE project_id=? AND id=?",
    JSON.stringify({
      $id: "proof-delete-push",
      $createdAt: stamp,
      $updatedAt: stamp,
      name: "Delete Device",
      userId: "proof-delete",
      providerId: "",
      providerType: "push",
      identifier: deletePush,
      expired: false,
    }),
    project,
    "proof-delete",
  ).run();
  response = await request(project, writeKey, "/v1/users/proof-delete", { method: "DELETE" });
  assert.equal(response.status, 204);
  sensitive(response, "user delete");
  const deleteEvent = await scalar(
    "SELECT payload FROM platform_outbox WHERE project_id=? AND event='users.proof-delete.delete' ORDER BY id DESC LIMIT 1",
    project,
  );
  assert.ok(deleteEvent, "delete event exists");
  assert.ok(!deleteEvent.payload.includes(deletePush), "delete event has no push token");
  assert.equal("targets" in JSON.parse(deleteEvent.payload), false, "delete event has no targets");
  for (const table of [
    "platform_sessions",
    "platform_account_tokens",
    "platform_mfa",
    "platform_mfa_challenges",
    "platform_memberships",
    "platform_identities",
    "platform_passkeys",
    "platform_legacy_identity_emails",
  ]) {
    assert.equal(await count(table, "proof-delete"), 0, table);
  }
  assert.equal(Number((await scalar("SELECT count(*) AS total FROM platform_users WHERE project_id=? AND id=?", project, "proof-delete")).total), 0);
  assert.equal(
    Number(
      (
        await scalar(
          "SELECT count(*) AS total FROM platform_identity_email_owners WHERE project_id=? AND user_id=?",
          project,
          "proof-delete",
        )
      ).total,
    ),
    0,
  );
  assert.ok(
    await scalar(
      "SELECT 1 AS present FROM platform_outbox WHERE project_id=? AND event=? AND audit_event='user.delete'",
      project,
      "users.proof-delete.delete",
    ),
  );
  response = await request(project, writeKey, "/v1/users/proof-delete", { method: "DELETE" });
  assert.equal(response.status, 404);
  assert.equal(response.body.type, "user_not_found");
  passed("delete_cascades_audit");

  // 12. Audit rows for the repaired admin MFA and passkey routes.
  const audit = async (event, resource) =>
    scalar(
      "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND event=? AND audit_resource=?",
      project,
      event,
      resource,
    );
  assert.ok((await audit("users.proof-mfa.update.mfa", "user/proof-mfa")).total > 0);
  assert.ok((await audit("users.proof-mfa.create.mfa.recovery-codes", "user/proof-mfa")).total > 0);
  assert.ok((await audit("users.proof-mfa.update.mfa.recovery-codes", "user/proof-mfa")).total > 0);
  assert.ok((await audit("users.proof-mfa.delete.mfa", "user/proof-mfa")).total > 0);
  assert.ok(
    (await scalar(
      "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND audit_event='passkey.update' AND audit_resource='user/proof-passkeys'",
      project,
    )).total > 0,
  );
  assert.ok(
    (await scalar(
      "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND audit_event='passkey.delete' AND audit_resource='user/proof-passkeys'",
      project,
    )).total > 0,
  );
  assert.equal((await request(project, writeKey, "/v1/users/proof-mfa/logs")).status, 404);
  passed("audit_rows");

  // 13. P-01/P-05: the key reads the stored credential fields (owner decision 2),
  // no push device credentials in any admin read, and no targets in any user
  // event payload.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-privacy",
      email: "proof-privacy@example.com",
      phone: "+16175551219",
      password: "Synthetic-pass-1234",
      name: "Privacy User",
    },
  });
  assert.equal(response.status, 201, JSON.stringify(response.body));
  await credentialUser(response.body, "privacy create");
  sensitive(response, "privacy create");
  const privacyPush = "privacy-device-token-qrst";
  await stmt(
    "UPDATE platform_users SET account_profile=json_set(account_profile,'$.targets', json_insert(coalesce(json_extract(account_profile,'$.targets'), json('[]')), '$[#]', json(?))) WHERE project_id=? AND id=?",
    JSON.stringify({
      $id: "proof-privacy-push",
      $createdAt: stamp,
      $updatedAt: stamp,
      name: "Privacy Device",
      userId: "proof-privacy",
      providerId: "",
      providerType: "push",
      identifier: privacyPush,
      expired: false,
    }),
    project,
    "proof-privacy",
  ).run();
  const maskedPush = (body) => body.targets.find((target) => target.providerType === "push");
  response = await request(project, writeKey, "/v1/users/proof-privacy");
  assert.equal(response.status, 200);
  await credentialUser(response.body, "privacy get");
  sensitive(response, "privacy get");
  assert.equal(maskedPush(response.body).identifier, "push:qrst");
  assert.equal(response.body.targets.find((target) => target.providerType === "email").identifier, "proof-privacy@example.com");
  assert.ok(!response.text.includes(privacyPush), "get response has no push token");
  response = await request(project, writeKey, "/v1/users?search=proof-privacy@example.com");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 1);
  await credentialUser(response.body.users[0], "privacy list");
  sensitive(response, "privacy list");
  assert.equal(maskedPush(response.body.users[0]).identifier, "push:qrst");
  assert.ok(!response.text.includes(privacyPush), "list response has no push token");

  response = await request(project, writeKey, "/v1/users/proof-privacy/labels", {
    method: "PUT",
    body: { labels: ["privacy"] },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  await credentialUser(response.body, "privacy labels");
  sensitive(response, "privacy labels");
  const updateEvent = await scalar(
    "SELECT payload FROM platform_outbox WHERE project_id=? AND event='users.proof-privacy.update.labels' ORDER BY id DESC LIMIT 1",
    project,
  );
  assert.ok(updateEvent, "labels event exists");
  assert.ok(!updateEvent.payload.includes(privacyPush), "update event has no push token");
  assert.equal("targets" in JSON.parse(updateEvent.payload), false, "update event has no targets");
  assert.deepEqual(JSON.parse(updateEvent.payload).labels, ["privacy"]);
  assert.equal(JSON.parse(updateEvent.payload).email, "proof-privacy@example.com");
  const createEvent = await scalar(
    "SELECT payload FROM platform_outbox WHERE project_id=? AND event='users.proof-privacy.create' LIMIT 1",
    project,
  );
  assert.ok(createEvent, "create event exists");
  assert.equal("targets" in JSON.parse(createEvent.payload), false, "create event has no targets");
  passed("privacy_redaction");

  // 14. P-02 (owner decision 3): a project key, read-only included, reads the
  // sealed third-party OAuth tokens of a user's sessions and identities, as the
  // reference's credential rules send them (Model/Session.php:61-81,
  // Model/Identity.php:55-83, Response.php:680-682; shared/api.php:388-394 exempts
  // keys from `setHideCredentials`). An impersonating actor gets empty fields.
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-oauth",
      email: "proof-oauth@example.com",
      password: "Synthetic-pass-1234",
      name: "OAuth User",
    },
  });
  assert.equal(response.status, 201);
  const oauthSession = await request(project, writeKey, "/v1/users/proof-oauth/sessions", { method: "POST" });
  assert.equal(oauthSession.status, 201, JSON.stringify(oauthSession.body));
  const oauthTokens = {
    providerAccessToken: "oauth-access-secret-123",
    providerRefreshToken: "oauth-refresh-secret-456",
    providerIdToken: "oauth-id-secret-789",
  };
  await db.batch([
    stmt(
      "UPDATE platform_sessions SET provider_credentials=? WHERE project_id=? AND user_id=? AND id=?",
      seal({
        project,
        user: "proof-oauth",
        purpose: "session-provider",
        record: oauthSession.body.$id,
        value: JSON.stringify(oauthTokens),
      }),
      project,
      "proof-oauth",
      oauthSession.body.$id,
    ),
    stmt(
      "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response,credentials) VALUES(?,?,?,?,?,?,?,?)",
      project,
      "proof-oauth-identity",
      "proof-oauth",
      "github",
      "proof-oauth-uid",
      "proof-oauth@example.com",
      "{}",
      seal({
        project,
        user: "proof-oauth",
        purpose: "identity",
        record: "proof-oauth-identity",
        value: JSON.stringify(oauthTokens),
      }),
    ),
  ]);
  const storedDigest = (
    await scalar(
      "SELECT secret_digest AS digest FROM platform_sessions WHERE project_id=? AND id=?",
      project,
      oauthSession.body.$id,
    )
  ).digest;
  for (const key of [writeKey, readKey]) {
    response = await request(project, key, "/v1/users/proof-oauth/sessions");
    assert.equal(response.status, 200, JSON.stringify(response.body));
    const listed = response.body.sessions.find((item) => item.$id === oauthSession.body.$id);
    assert.ok(listed, "oauth session listed");
    assert.equal(listed.providerAccessToken, oauthTokens.providerAccessToken);
    assert.equal(listed.providerRefreshToken, oauthTokens.providerRefreshToken);
    // `secret` is `sensitive`, shown to a key (Model/Session.php:186-193,
    // Response.php:669-677): the stored hash, never the raw session secret.
    assert.equal(listed.secret, storedDigest);
    assert.match(listed.secret, /^[0-9a-f]{64}$/);
    sensitive(response, "oauth session list");
  }
  for (const key of [writeKey, readKey]) {
    response = await request(
      project,
      key,
      "/v1/users/identities?" + query({ method: "equal", attribute: "userId", values: ["proof-oauth"] }),
    );
    assert.equal(response.status, 200, JSON.stringify(response.body));
    assert.equal(response.body.total, 1);
    assert.equal(response.body.identities[0].providerAccessToken, oauthTokens.providerAccessToken);
    assert.equal(response.body.identities[0].providerRefreshToken, oauthTokens.providerRefreshToken);
    assert.equal(response.body.identities[0].providerIdToken, oauthTokens.providerIdToken);
    sensitive(response, "oauth identity list");
  }
  // Impersonation sends the credential rule defaults (Response.php:680-682).
  response = await request(project, undefined, "/v1/account/identities", {
    headers: { ...actorHeaders, "x-appwrite-impersonate-user-id": "proof-oauth" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal(response.body.total, 1);
  assert.equal(response.body.identities[0].providerAccessToken, "");
  assert.equal(response.body.identities[0].providerRefreshToken, "");
  assert.equal(response.body.identities[0].providerIdToken, "");
  for (const token of Object.values(oauthTokens)) {
    assert.ok(!response.text.includes(token), "impersonated identity list leaks " + token);
  }
  passed("oauth_tokens_for_keys");

  // 15. P-14: a corrected e-mail releases the old address and its ownership row,
  // unless an OAuth identity still claims it.
  const ownerOf = async (email) =>
    scalar(
      "SELECT user_id FROM platform_identity_email_owners WHERE project_id=? AND email=?",
      project,
      email.toLowerCase(),
    );
  const legacyCount = async (user, email) =>
    Number(
      (
        await scalar(
          "SELECT count(*) AS total FROM platform_legacy_identity_emails WHERE project_id=? AND user_id=? AND lower(email)=?",
          project,
          user,
          email.toLowerCase(),
        )
      ).total,
    );
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-owner-old",
      email: "proof-owner-old@example.com",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  await stmt(
    "INSERT INTO platform_legacy_identity_emails(project_id,user_id,email) VALUES(?,?,?)",
    project,
    "proof-owner-old",
    "proof-owner-old@example.com",
  ).run();
  assert.equal((await ownerOf("proof-owner-old@example.com")).user_id, "proof-owner-old");
  response = await request(project, writeKey, "/v1/users/proof-owner-old/email", {
    method: "PATCH",
    body: { email: "proof-owner-new@example.com" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  sensitive(response, "ownership email change");
  assert.equal(await legacyCount("proof-owner-old", "proof-owner-old@example.com"), 0);
  assert.equal(await ownerOf("proof-owner-old@example.com"), null);
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: { userId: "proof-owner-reuse", email: "proof-owner-old@example.com", password: "Synthetic-pass-1234" },
  });
  assert.equal(response.status, 201, JSON.stringify(response.body));
  response = await request(project, writeKey, "/v1/users", {
    method: "POST",
    body: {
      userId: "proof-owner-identity",
      email: "proof-owner-identity@example.com",
      password: "Synthetic-pass-1234",
    },
  });
  assert.equal(response.status, 201);
  await stmt(
    "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
    project,
    "proof-owner-identity-row",
    "proof-owner-identity",
    "github",
    "proof-owner-identity-uid",
    "proof-owner-identity@example.com",
    "{}",
  ).run();
  assert.equal((await ownerOf("proof-owner-identity@example.com")).user_id, "proof-owner-identity");
  response = await request(project, writeKey, "/v1/users/proof-owner-identity/email", {
    method: "PATCH",
    body: { email: "proof-owner-identity-new@example.com" },
  });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  assert.equal((await ownerOf("proof-owner-identity@example.com")).user_id, "proof-owner-identity");
  passed("email_ownership_release");

  // 16. Import variants reject malformed verifiers before writing a user.
  const invalidHashes = [
    ["md5", { password: "short" }, "md5 length"],
    ["bcrypt", { password: "not-a-bcrypt-hash" }, "bcrypt format"],
    ["argon2", { password: "not-an-argon2-hash" }, "argon2 format"],
    ["sha", { password: "4243da0a694e8a2f727c8060fe0507c8fa01ca68146c76d2c190805b638c20c6", passwordVersion: "md4" }, "sha version"],
    ["scrypt", { password: "3fdef49701bc4cfaacd551fe017283513284b4731e6945c263246ef948d3cf63", passwordCpu: 16384 }, "scrypt salt"],
    ["scrypt-modified", { password: "UlM7JiXRcQhzAGlaonpSqNSLIz475WMddOgLjej5De9vxTy48K6WtqlEzrRFeK4t0COfMhWCb8wuMHgxOFCHFQ==", passwordSalt: "UxLMreBr6tYyjQ==" }, "scrypt-modified separator"],
    ["phpass", { password: "not-a-phpass-hash" }, "phpass format"],
  ];
  for (const [index, [path, extra, label]] of invalidHashes.entries()) {
    response = await request(project, writeKey, `/v1/users/${path}`, {
      method: "POST",
      body: {
        userId: `invalid-hash-${index}`,
        email: `invalid-hash-${index}@example.com`,
        name: `Invalid ${index}`,
        ...extra,
      },
    });
    assert.equal(response.status, 400, label + ": " + JSON.stringify(response.body));
  }
  passed("hash_variant_validation");

  process.stdout.write(
    JSON.stringify({ suite: "users-admin-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}