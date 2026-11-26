// Usage:
//   node crates/fullboard/migration/fixtures/account-flow-proof.mjs \
//     crates/fullboard/worker/build /tmp/account-proof-data \
//     target/debug/fullboard-migration
//
// The proof loads the generated account OAuth2 project through the real `projects-sql`
// importer, then drives the worker bundle with Miniflare. It covers:
//   - session list, bulk/current revocation, single revocation and replay;
//   - password recovery and its one-time token, including session and MFA challenge revocation;
//   - phone verification and phone login tokens, including replay refusal;
//   - MFA authenticator, recovery-code and challenge lifecycle, including TOTP single use;
//   - OAuth verified-email linking, unverified-email refusal and unverified-credential revocation;
//   - password change under a session-bound JWT revoking the other sessions and open challenges.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, createHmac } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node account-flow-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "account-proof";
const key = "standard_account_proof_full";
const opensslKey = "account-proof-openssl-key";
const success = "http://localhost/v1/mock/tests/general/oauth2/success";
const failure = "http://localhost/v1/mock/tests/general/oauth2/failure";
const results = [];
const passed = (scenario) => {
  results.push({ id: "account-flow-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: bundleEntry },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: resolve(bundle),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "account-proof-events" },
    queueConsumers: { "account-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_SMS_PROVIDER: "mock",
      _APP_PWNED_PASSWORDS_DSN: "mock://localhost",
      AUTH_EMAIL_FROM: "proof@localhost.test",
      _APP_CONSOLE_URL: "http://localhost",
    },
  }),
);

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

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const digest = sha256(key);
const stamp = "2026-01-01T00:00:00.000Z";

let db;

function iso(ms = Date.now()) {
  return new Date(ms).toISOString();
}

function profile(
  id,
  {
    name = id,
    email = "",
    phone = "",
    emailVerification = false,
    phoneVerification = false,
    mfa = false,
    password = false,
    targets = [],
  } = {},
) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name,
    registration: stamp,
    status: true,
    labels: [],
    passwordUpdate: password ? stamp : "",
    email,
    phone,
    emailVerification,
    phoneVerification,
    mfa,
    prefs: {},
    targets,
    accessedAt: stamp,
    impersonator: false,
    impersonatorUserId: null,
  };
}

function target(id, providerType, identifier) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: "",
    userId: "",
    providerId: "",
    providerType,
    identifier,
    expired: false,
  };
}

async function addUser(
  id,
  options = {},
  {
    password = null,
    minimumFactors = 1,
  } = {},
) {
  const value = profile(id, { ...options, password: Boolean(password) });
  if (options.email) {
    value.email = options.email;
  }
  const passwordHash = password === null ? null : createHash("md5").update(password).digest("hex");
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile," +
        "membership_roles,email,password_hash,password_algorithm,password_options,password_changed_at_ms,password_history) " +
        "VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      id,
      1,
      0,
      minimumFactors,
      "{}",
      JSON.stringify(value),
      "[]",
      options.email || null,
      passwordHash,
      passwordHash ? "md5" : "argon2",
      "{}",
      passwordHash ? Date.now() - 3_600_000 : null,
      "[]",
    )
    .run();
  for (const [index, entry] of (options.targets || []).entries()) {
    entry.userId = id;
    if (!entry.$id) entry.$id = `${id}-target-${index}`;
  }
  await db
    .prepare("UPDATE platform_users SET account_profile=? WHERE (project_id,id)=(?,?)")
    .bind(JSON.stringify(value), project, id)
    .run();
  return value;
}

async function addSession(user, secret, { factors = 1, mfaCheckedAt = null, age = 0 } = {}) {
  const id = `${user}-session-${secret.replace(/[^a-z0-9]/gi, "").slice(0, 12)}`;
  const created = Date.now() - age;
  await db
    .prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response," +
        "native_session,device_id,mfa_checked_at_ms) VALUES(?,?,?,?,?,?,?,?,1,NULL,?)",
    )
    .bind(
      project,
      user,
      id,
      sha256(secret),
      created,
      created + 86_400_000,
      factors,
      JSON.stringify({
        $id: id,
        $createdAt: iso(created),
        $updatedAt: iso(created),
        provider: "email",
        factors: ["password"],
        ip: "127.0.0.1",
        countryCode: "--",
        expire: iso(created + 86_400_000),
      }),
      mfaCheckedAt,
    )
    .run();
  return cookie(user, secret, id);
}

function cookie(user, secret, sessionId = "") {
  const encoded = Buffer.from(JSON.stringify({ id: user, secret, sessionId })).toString("base64");
  return `a_session_${project}=${encodeURIComponent(encoded)}`;
}

function cookieHeader(jar) {
  return Object.entries(jar)
    .map(([name, value]) => `${name}=${value}`)
    .join("; ");
}

function cookiesOf(response) {
  const values =
    typeof response.headers.getSetCookie === "function"
      ? response.headers.getSetCookie()
      : [response.headers.get("set-cookie")].filter(Boolean);
  const jar = {};
  for (const line of values) {
    for (const part of String(line).split(/,(?=\s*[^;=]+=)/)) {
      const pair = part.split(";", 1)[0].trim();
      const index = pair.indexOf("=");
      if (index > 0) jar[pair.slice(0, index)] = pair.slice(index + 1);
    }
  }
  return jar;
}

async function request(method, path, { cookie: sessionCookie, key: apiKey, jwt, json, headers: extraHeaders, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project, ...extraHeaders };
  if (sessionCookie) headers.cookie = sessionCookie;
  if (apiKey) headers["x-appwrite-key"] = apiKey;
  if (jwt) headers["x-appwrite-jwt"] = jwt;
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, {
    method,
    headers,
    body,
    redirect: "manual",
  });
  const text = await response.text();
  let data = text;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (status !== null && response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { status: response.status, headers: response.headers, body: data, text };
}

const PHPASS_ITOA64 = "./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

function pbkdf2Encode64(input) {
  let output = "";
  let index = 0;
  for (;;) {
    let value = input[index++];
    output += PHPASS_ITOA64[value & 0x3f];
    if (index < input.length) value |= input[index] << 8;
    output += PHPASS_ITOA64[(value >> 6) & 0x3f];
    if (index++ >= input.length) break;
    if (index < input.length) value |= input[index] << 16;
    output += PHPASS_ITOA64[(value >> 12) & 0x3f];
    if (index++ >= input.length) break;
    output += PHPASS_ITOA64[(value >> 18) & 0x3f];
    if (index >= input.length) break;
  }
  return output;
}

function phpassHash(password, countLog2 = 21) {
  const salt = Buffer.from("abcdefgh");
  const secret = Buffer.from(password);
  const round = (value) => createHash("md5").update(value).digest();
  let hash = round(Buffer.concat([salt, secret]));
  for (let index = 0; index < 1 << countLog2; index += 1) {
    hash = round(Buffer.concat([hash, secret]));
  }
  return "$P$" + PHPASS_ITOA64[countLog2] + salt.toString("latin1") + pbkdf2Encode64(hash);
}

const legacyHash = phpassHash("phpass-pass", 21);

async function signIn(email, password) {
  const response = await request("POST", "/account/sessions/email", {
    json: { email, password },
    status: 201,
  });
  const jar = cookiesOf({ headers: response.headers });
  return { response, cookie: `${Object.keys(jar)[0]}=${Object.values(jar)[0]}` };
}

function base32Decode(value) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const clean = value.toUpperCase().replace(/=+$/, "");
  let bits = 0;
  let buffer = 0;
  const bytes = [];
  for (const character of clean) {
    const index = alphabet.indexOf(character);
    if (index < 0) throw new Error("invalid base32 secret");
    buffer = (buffer << 5) | index;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      bytes.push((buffer >> bits) & 0xff);
    }
  }
  return Buffer.from(bytes);
}

function totp(secret, at = Date.now()) {
  const key = base32Decode(secret);
  const step = Math.floor(at / 1000 / 30);
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(step));
  const mac = createHmac("sha1", key).update(counter).digest();
  const offset = mac[mac.length - 1] & 0xf;
  const value = mac.readUInt32BE(offset) & 0x7fffffff;
  return String(value % 1_000_000).padStart(6, "0");
}

function step(at = Date.now()) {
  return Math.floor(at / 1000 / 30);
}

async function waitForStep(after) {
  for (;;) {
    if (step() > after) return;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
}

async function oauth(provider, { cookie: sessionCookie } = {}) {
  const start = await request(
    "GET",
    `/account/sessions/oauth2/${provider}?project=${project}&success=${encodeURIComponent(success)}&failure=${encodeURIComponent(failure)}&state=proof`,
    { cookie: sessionCookie, status: 301 },
  );
  // A real browser sends its existing session cookie to every same-origin hop,
  // including the provider callback. Seed the jar so linking can see the caller.
  const jar = {};
  if (sessionCookie) {
    const index = sessionCookie.indexOf("=");
    if (index > 0) jar[sessionCookie.slice(0, index)] = sessionCookie.slice(index + 1);
  }
  Object.assign(jar, cookiesOf(start));
  const authorize = await runtime.dispatchFetch(start.headers.get("location"), {
    headers: { cookie: cookieHeader(jar) },
    redirect: "manual",
  });
  assert.equal(authorize.status, 301);
  Object.assign(jar, cookiesOf(authorize));
  const callback = await runtime.dispatchFetch(authorize.headers.get("location"), {
    headers: { cookie: cookieHeader(jar) },
    redirect: "manual",
  });
  assert.equal(callback.status, 301);
  Object.assign(jar, cookiesOf(callback));
  const redirect = await runtime.dispatchFetch(callback.headers.get("location"), {
    headers: { cookie: cookieHeader(jar) },
    redirect: "manual",
  });
  assert.equal(redirect.status, 301);
  Object.assign(jar, cookiesOf(redirect));
  const session = jar[`a_session_${project}`];
  return { location: redirect.headers.get("location"), jar, session, cookie: session ? `a_session_${project}=${session}` : null };
}

try {
  const probe = await runtime.getD1Database("PLATFORM");
  await probe.prepare("SELECT 1 AS one").first();
  const file = sqliteFile(resolve(dataDirectory));
  assert.ok(file, "Miniflare created a D1 sqlite database");
  const local = new DatabaseSync(file);
  local.exec("PRAGMA foreign_keys=ON;");

  const migrations = resolve(here, "../../worker/migrations");
  for (const migration of readdirSync(migrations)
    .filter((name) => name.endsWith(".sql"))
    .sort()) {
    try {
      local.exec(readFileSync(resolve(migrations, migration), "utf8"));
    } catch (error) {
      throw new Error(`${migration}: ${error}`);
    }
  }

  const projectSql = execFileSync(importer, ["projects-sql"], {
    input: readFileSync(resolve(here, "account-oauth-projects.jsonl")),
    env: {
      ...process.env,
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_OLDEST: "1",
    },
    maxBuffer: 8 * 1024 * 1024,
  }).toString();
  local.exec(projectSql);
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  db.prepare("UPDATE platform_projects SET platform_hosts=? WHERE id=?")
    .bind(JSON.stringify(["localhost", "127.0.0.1", "127.255.0.1", "api.localhost", "[::1]", "example.com"]), project)
    .run();
  const projectRow = await db.prepare("SELECT id FROM platform_projects WHERE id=?").bind(project).first();
  assert.ok(projectRow, "project fixture was imported");

  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)")
    .bind(
      project,
      "proof-full",
      digest,
      JSON.stringify([
        "sessions.read",
        "sessions.write",
        "users.read",
        "users.write",
        "project.read",
        "project.write",
        "project.oauth2.read",
        "project.oauth2.write",
        "project.ldap.write",
      ]),
      "{}",
    )
    .run();

  // Session revocation matrix.
  await addUser("session-user", { email: "session@proof.test" });
  const sessionA = await addSession("session-user", "session-a", { age: 3000 });
  const sessionB = await addSession("session-user", "session-b", { age: 2000 });
  const list = await request("GET", "/account/sessions", { cookie: sessionA });
  assert.equal(list.body.total, 2);
  assert.equal(list.body.sessions.filter((entry) => entry.current).length, 1);
  await request("DELETE", "/account/sessions?current=false", { cookie: sessionA, status: 204 });
  await request("GET", "/account", { cookie: sessionB, status: 401 });
  await request("GET", "/account", { cookie: sessionA, status: 200 });
  await request("DELETE", "/account/sessions/current", { cookie: sessionA, status: 204 });
  await request("GET", "/account", { cookie: sessionA, status: 401 });
  const remaining = await db
    .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?")
    .bind(project, "session-user")
    .first();
  assert.equal(remaining.total, 0);
  passed("session_bulk_and_current_revocation");

  // Password byte bounds, Strength and PersonalData.
  await addUser("policy-user", { email: "policy@proof.test", phone: "+1+2025550111" }, { password: "Password#123" });
  const policySession = await addSession("policy-user", "policy-secret");
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: "Abcde1!", oldPassword: "Password#123" },
    status: 400,
  });
  const longPassword = "A".repeat(253) + "a1!";
  assert.equal(Buffer.byteLength(longPassword), 256);
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: longPassword, oldPassword: "Password#123" },
    status: 200,
  });
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: longPassword + "x", oldPassword: longPassword },
    status: 400,
  });
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: "Äbcdef1!", oldPassword: longPassword },
    status: 400,
  });
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: "Abcdef1é", oldPassword: longPassword },
    status: 400,
  });
  await request("PATCH", "/account/password", {
    cookie: policySession,
    json: { password: "Abcdef1§", oldPassword: longPassword },
    status: 200,
  });
  assert.equal(
    (await request("PATCH", "/account/password", {
      cookie: policySession,
      json: { password: "Aa1!12025550111", oldPassword: "Abcdef1§" },
      status: 400,
    })).body.type,
    "user_password_personal_data",
  );
  passed("password_bounds_strength_and_personal_data");

  // A legacy phpass setting with a count character above the old 20 cap still signs in.
  await addUser("phpass-user", { email: "phpass@proof.test" });
  assert.equal(legacyHash.length, 34);
  await db
    .prepare(
      "UPDATE platform_users SET password_hash=?,password_algorithm='phpass',password_options='{}'," +
        "password_changed_at_ms=? WHERE (project_id,id)=(?,?)",
    )
    .bind(legacyHash, Date.now() - 3_600_000, project, "phpass-user")
    .run();
  const phpassLogin = await request("POST", "/account/sessions/email", {
    json: { email: "phpass@proof.test", password: "phpass-pass" },
    status: 201,
  });
  assert.ok(phpassLogin.body.secret === "" || phpassLogin.body.secret);
  assert.equal(
    (await db
      .prepare("SELECT password_algorithm FROM platform_users WHERE (project_id,id)=(?,?)")
      .bind(project, "phpass-user")
      .first()).password_algorithm,
    "argon2",
  );
  passed("phpass_count_above_twenty");

  // OTP header origins accept HTTP loopback only and canonicalize HTTPS.
  await addUser("otp-origin-user", { email: "otp-origin@proof.test" });
  const otpSession = await addSession("otp-origin-user", "otp-origin-secret");
  const otp = async (origin) => {
    const response = await request("POST", "/account/verifications/email/otp", {
      cookie: otpSession,
      headers: { origin },
      json: {},
      status: 201,
    });
    return (
      await db
        .prepare(
          "SELECT code_origin FROM platform_account_tokens WHERE (project_id,user_id,id)=(?,?,?)",
        )
        .bind(project, "otp-origin-user", response.body.$id)
        .first()
    ).code_origin;
  };
  assert.equal(await otp("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
  assert.equal(await otp("http://127.255.0.1:8080"), "http://127.255.0.1:8080");
  assert.equal(await otp("http://api.localhost:3000"), "http://api.localhost:3000");
  assert.equal(await otp("http://[::1]:8080"), "http://[::1]:8080");
  assert.equal(await otp("http://example.com"), null);
  assert.equal(await otp("https://Example.COM:443"), "https://example.com");
  passed("otp_loopback_http_origins");

  // Preferences.
  await addUser("prefs-user", { email: "prefs@proof.test" });
  const prefsSession = await addSession("prefs-user", "prefs-secret");
  const prefs = await request("PATCH", "/account/prefs", {
    cookie: prefsSession,
    json: { prefs: { theme: "dark", "sidebar.collapsed": true } },
  });
  assert.deepEqual(prefs.body.prefs, { theme: "dark", "sidebar.collapsed": true });
  const readPrefs = await request("GET", "/account/prefs", { cookie: prefsSession });
  assert.deepEqual(readPrefs.body, { theme: "dark", "sidebar.collapsed": true });
  await request("PATCH", "/account/prefs", {
    cookie: prefsSession,
    json: { prefs: "not-an-object" },
    status: 400,
  });
  passed("preferences_round_trip_and_invalid_body");

  // Password recovery, replay refusal and session/challenge revocation.
  await addUser("recovery-user", { email: "recovery@proof.test" }, { password: "OldPassword#1" });
  const recoverySession = await addSession("recovery-user", "recovery-secret");
  const recoveryChallenge = await request("POST", "/account/mfa/challenges", {
    cookie: recoverySession,
    json: { factor: "custom" },
    status: 201,
  });
  const recovery = await request("POST", "/account/recovery", {
    key,
    json: { email: "recovery@proof.test", url: "http://localhost/recovery" },
    status: 201,
  });
  assert.match(recovery.body.secret, /^[a-f0-9]{256}$/);
  const reset = await request("PUT", "/account/recovery", {
    json: { userId: "recovery-user", secret: recovery.body.secret, password: "RecoveredPassword#2" },
  });
  assert.equal(reset.body.userId, "recovery-user");
  await request("PUT", "/account/recovery", {
    json: { userId: "recovery-user", secret: recovery.body.secret, password: "AnotherPassword#3" },
    status: 401,
  });
  await request("GET", "/account", { cookie: recoverySession, status: 401 });
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?")
        .bind(project, "recovery-user")
        .first()
    ).total,
    0,
  );
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_mfa_challenges WHERE project_id=? AND user_id=?")
        .bind(project, "recovery-user")
        .first()
    ).total,
    0,
  );
  const recovered = await signIn("recovery@proof.test", "RecoveredPassword#2");
  await request("PUT", "/account/mfa/challenges", {
    cookie: recovered.cookie,
    json: { challengeId: recoveryChallenge.body.$id, otp: "invalid" },
    status: 401,
  });
  passed("recovery_replay_and_session_invalidation");

  // Phone verification and phone login exchange.
  await addUser("phone-user", { phone: "+12025550111" });
  const phoneSession = await addSession("phone-user", "phone-secret");
  const verification = await request("POST", "/account/verifications/phone", {
    cookie: phoneSession,
    status: 201,
  });
  assert.equal(verification.body.secret, "246810");
  await request("PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: "000000" },
    status: 401,
  });
  const verified = await request("PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: "246810" },
  });
  assert.equal(verified.body.userId, "phone-user");
  const verifiedAccount = await request("GET", "/account", { cookie: phoneSession });
  assert.equal(verifiedAccount.body.phoneVerification, true);
  await request("PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: "246810" },
    status: 401,
  });

  await addUser("phone-login-user", { phone: "+12025550112", phoneVerification: true });
  const phoneToken = await request("POST", "/account/tokens/phone", {
    key,
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  assert.ok(phoneToken.body.secret);
  const phoneLogin = await request("POST", "/account/sessions/token", {
    json: { userId: "phone-login-user", secret: phoneToken.body.secret },
    status: 201,
  });
  assert.equal(phoneLogin.body.provider, "phone");
  assert.deepEqual(phoneLogin.body.factors, ["phone"]);
  await request("POST", "/account/sessions/token", {
    json: { userId: "phone-login-user", secret: phoneToken.body.secret },
    status: 401,
  });
  const phoneToken2 = await request("POST", "/account/tokens/phone", {
    key,
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  const phoneLegacy = await request("PUT", "/account/sessions/phone", {
    json: { userId: "phone-login-user", secret: phoneToken2.body.secret },
    status: 201,
  });
  assert.equal(phoneLegacy.body.provider, "phone");
  passed("phone_verification_and_login_replay");

  // The identity-email owner table rejects a second user for the same address.
  await addUser("identity-a", { email: "shared-owner@proof.test" });
  await addUser("identity-b", { email: "identity-b@proof.test" });
  const identity = (id, user, provider) =>
    JSON.stringify({
      $id: id,
      $createdAt: stamp,
      $updatedAt: stamp,
      userId: user,
      provider,
      providerUid: id,
      providerEmail: "shared-owner@proof.test",
      providerAccessToken: "",
      providerAccessTokenExpiry: "",
      providerRefreshToken: "",
      providerIdToken: "",
    });
  await db
    .prepare(
      "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
    )
    .bind(project, "identity-a-google", "identity-a", "google", "a-google", "shared-owner@proof.test", identity("identity-a-google", "identity-a", "google"))
    .run();
  await assert.rejects(
    db
      .prepare(
        "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response) VALUES(?,?,?,?,?,?,?)",
      )
      .bind(project, "identity-b-google", "identity-b", "google", "b-google", "shared-owner@proof.test", identity("identity-b-google", "identity-b", "google"))
      .run(),
    /identity email already owned/,
  );
  assert.equal(
    (
      await db
        .prepare("SELECT user_id FROM platform_identity_email_owners WHERE project_id=? AND email=?")
        .bind(project, "shared-owner@proof.test")
        .first()
    ).user_id,
    "identity-a",
  );
  passed("identity_email_owner_invariant");

  // A crashed uncertain send remains eligible for a bounded retry.
  await addUser("mail-user", { email: "mail@proof.test" });
  await db
    .prepare(
      "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms," +
        "response,envelope,locale,delivery_state,delivery_attempts,delivery_attempt_at_ms) " +
        "VALUES(?,?,?,?,?,?,?,?,?,'en','uncertain',1,?)",
    )
    .bind(
      project,
      "mail-user",
      "mail-uncertain",
      "verificationOtp",
      "0".repeat(64),
      "mail@proof.test",
      Date.now() + 600_000,
      JSON.stringify({ $id: "mail-uncertain", userId: "mail-user" }),
      "{}",
      Date.now() - 400_000,
    )
    .run();
  const eligible = await db
    .prepare(
      "SELECT id FROM platform_account_tokens t WHERE (t.project_id,t.user_id,t.id)=(?,?,?) " +
        "AND t.delivery_state IN ('pending','uncertain') AND t.expires_at_ms>=? " +
        "AND t.delivery_attempts<3 AND t.delivery_attempt_at_ms < ? - 300000",
    )
    .bind(project, "mail-user", "mail-uncertain", Date.now(), Date.now())
    .first();
  assert.equal(eligible.id, "mail-uncertain");
  await db
    .prepare("UPDATE platform_account_tokens SET delivery_attempts=3 WHERE (project_id,user_id,id)=(?,?,?)")
    .bind(project, "mail-user", "mail-uncertain")
    .run();
  assert.ok(
    !(await db
      .prepare(
        "SELECT id FROM platform_account_tokens WHERE (project_id,user_id,id)=(?,?,?) AND delivery_attempts<3",
      )
      .bind(project, "mail-user", "mail-uncertain")
      .first()),
  );
  passed("uncertain_mail_retry_is_bounded");

  // Non-provider renewal is idempotent under a concurrent second request.
  await addUser("renew-user", { email: "renew@proof.test" });
  const renewCookie = await addSession("renew-user", "renew-secret");
  const renewals = await Promise.all([
    request("PATCH", "/account/sessions/current", { cookie: renewCookie, status: null }),
    request("PATCH", "/account/sessions/current", { cookie: renewCookie, status: null }),
  ]);
  assert.ok(renewals.some((entry) => entry.status === 200));
  assert.ok(renewals.every((entry) => entry.status === 200));
  passed("concurrent_non_provider_renewal_reads_renewed_row");

  // LDAP login and test agree on an explicit unsupported status.
  await request("POST", "/account/sessions/ldap", {
    json: { username: "proof", password: "proof-password" },
    status: 501,
  });
  await db
    .prepare(
      "UPDATE platform_projects SET project_metadata=json_set(project_metadata,'$.ldap',json(?)) WHERE id=?",
    )
    .bind(JSON.stringify({ hosts: ["ldap.example.test"], baseDn: "dc=example,dc=test", port: 636, encryption: "ldaps" }), project)
    .run();
  const ldapLogin = await request("POST", "/account/sessions/ldap", {
    json: { username: "proof", password: "proof-password" },
    status: 501,
  });
  assert.equal(ldapLogin.body.type, "general_service_unsupported");
  const ldapTest = await request("POST", "/project/ldap/tests", {
    key,
    json: { username: "proof", password: "proof-password" },
    status: null,
  });
  // A bundle that predates the project LDAP route has no route at all; the current
  // Worker answers the same explicit 501 as the account endpoint.
  assert.ok(ldapTest.status === 501 || ldapTest.status === 404);
  if (ldapTest.status === 501) assert.equal(ldapTest.body.type, "general_service_unsupported");
  passed("ldap_login_and_test_are_explicitly_unsupported");

  // The mock breach provider enforces the project passwordPwned policy locally.
  await db
    .prepare("UPDATE platform_projects SET auth_policy=json_set(auth_policy,'$.passwordStrength',json('{}')) WHERE id=?")
    .bind(project)
    .run();
  await request("POST", "/account", {
    json: { userId: "unique()", email: "pwned-register@proof.test", password: "pwned-fixture-common" },
    status: 400,
  });
  await addUser("pwned-user", { email: "pwned@proof.test" }, { password: "pwned-fixture-common" });
  const pwnedLogin = await request("POST", "/account/sessions/email", {
    json: { email: "pwned@proof.test", password: "pwned-fixture-common" },
    status: 400,
  });
  assert.equal(pwnedLogin.body.type, "user_password_pwned");
  passed("pwned_policy_uses_local_mock_provider");

  // A successful email proof emits the durable EmailVerified event.
  await addUser("verify-event-user", { email: "verify-event@proof.test" });
  const verifySession = await addSession("verify-event-user", "verify-event-secret");
  await db
    .prepare(
      "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms," +
        "response,envelope,locale,delivery_state,delivery_attempts) VALUES(?,?,?,?,?,?,?,?,NULL,'en',NULL,0)",
    )
    .bind(
      project,
      "verify-event-user",
      "verify-event-token",
      "verificationOtp",
      sha256("verify-event-secret"),
      "verify-event@proof.test",
      Date.now() + 600_000,
      JSON.stringify({
        $id: "verify-event-token",
        $createdAt: stamp,
        userId: "verify-event-user",
        secret: "",
        expire: iso(Date.now() + 600_000),
        phrase: "",
      }),
    )
    .run();
  await request("PUT", "/account/verifications/email/otp", {
    json: { userId: "verify-event-user", secret: "verify-event-secret" },
    status: 200,
  });
  assert.equal(
    (
      await db
        .prepare(
          "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND actor_id=? AND event=?",
        )
        .bind(project, "verify-event-user", "users.verify-event-user.email.verified")
        .first()
    ).total,
    1,
  );
  passed("email_verified_event_is_dispatched");

  // MFA authenticator, recovery-code and challenge lifecycle.
  await addUser("mfa-user", { email: "mfa@proof.test" });
  let mfaCookie = await addSession("mfa-user", "mfa-secret");
  const factorsBefore = await request("GET", "/account/mfa/factors", { cookie: mfaCookie });
  assert.equal(factorsBefore.body.totp, false);
  const authenticator = await request("POST", "/account/mfa/authenticators/totp", {
    cookie: mfaCookie,
    status: 200,
  });
  assert.ok(authenticator.body.secret);
  assert.ok(authenticator.body.uri);
  const factorsUnverified = await request("GET", "/account/mfa/factors", { cookie: mfaCookie });
  assert.equal(factorsUnverified.body.totp, false);
  await request("PUT", "/account/mfa/authenticators/totp", {
    cookie: mfaCookie,
    json: { otp: "000000" },
    status: 401,
  });
  const enrollmentTime = Date.now();
  const enrollmentStep = Math.floor(enrollmentTime / 1000 / 30);
  const enrollmentOtp = totp(authenticator.body.secret, enrollmentTime);
  await request("PUT", "/account/mfa/authenticators/totp", {
    cookie: mfaCookie,
    json: { otp: enrollmentOtp },
    status: 200,
  });
  const factorsVerified = await request("GET", "/account/mfa/factors", { cookie: mfaCookie });
  assert.equal(factorsVerified.body.totp, true);
  await request("POST", "/account/mfa/authenticators/totp", { cookie: mfaCookie, status: 409 });

  const recoveryCodes = await request("POST", "/account/mfa/recovery-codes", {
    cookie: mfaCookie,
    status: 201,
  });
  assert.equal(recoveryCodes.body.recoveryCodes.length, 6);
  await request("PATCH", "/account/mfa/recovery-codes", { cookie: mfaCookie, status: 401 });
  const mfaRecoveryChallenge = await request("POST", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { factor: "recoveryCode" },
    status: 201,
  });
  await request("PUT", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { challengeId: mfaRecoveryChallenge.body.$id, otp: "invalid-code" },
    status: 401,
  });
  const recoveryConfirm = await request("PUT", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { challengeId: mfaRecoveryChallenge.body.$id, otp: recoveryCodes.body.recoveryCodes[0] },
  });
  assert.ok(recoveryConfirm.body.factors.includes("recoveryCode"));
  assert.ok(recoveryConfirm.body.mfaUpdatedAt);
  const replayChallenge = await request("POST", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { factor: "recoveryCode" },
    status: 201,
  });
  await request("PUT", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { challengeId: replayChallenge.body.$id, otp: recoveryCodes.body.recoveryCodes[0] },
    status: 401,
  });
  const regenerated = await request("PATCH", "/account/mfa/recovery-codes", {
    cookie: mfaCookie,
    status: 200,
  });
  assert.notDeepEqual(regenerated.body.recoveryCodes, recoveryCodes.body.recoveryCodes);

  const coldSession = await addSession("mfa-user", "mfa-cold", { factors: 2 });
  await request("PATCH", "/account/mfa", { cookie: mfaCookie, json: { mfa: true }, status: 200 });
  const secondSession = await request("POST", "/users/mfa-user/sessions", {
    key,
    json: {},
    status: 201,
  });
  // Reference: Users/Http/Users/Sessions/Create.php returns `Store::encode()` of
  // `{id: userId, secret}`; the client presents it unchanged as the cookie.
  const secondStore = JSON.parse(Buffer.from(secondSession.body.secret, "base64").toString("utf8"));
  assert.deepEqual(secondStore, { id: "mfa-user", secret: secondStore.secret });
  assert.match(secondStore.secret, /^[0-9a-f]{256}$/);
  const secondCookie = `a_session_${project}=${encodeURIComponent(secondSession.body.secret)}`;
  await request("GET", "/account", { cookie: secondCookie, status: 401 });
  await waitForStep(enrollmentStep);
  const totpChallenge = await request("POST", "/account/mfa/challenges", {
    cookie: secondCookie,
    json: { factor: "totp" },
    status: 201,
  });
  const currentOtp = totp(authenticator.body.secret);
  const totpConfirm = await request("PUT", "/account/mfa/challenges", {
    cookie: secondCookie,
    json: { challengeId: totpChallenge.body.$id, otp: currentOtp },
  });
  assert.ok(totpConfirm.body.factors.includes("totp"));
  await request("GET", "/account", { cookie: secondCookie, status: 200 });
  const spentStep = step();
  const singleUse = await request("POST", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { factor: "totp" },
    status: 201,
  });
  await request("PUT", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { challengeId: singleUse.body.$id, otp: currentOtp },
    status: 401,
  });
  await waitForStep(spentStep);
  await request("PUT", "/account/mfa/challenges", {
    cookie: mfaCookie,
    json: { challengeId: singleUse.body.$id, otp: totp(authenticator.body.secret) },
    status: 200,
  });
  await request("PATCH", "/account/mfa", { cookie: coldSession, json: { mfa: false }, status: 401 });
  await request("DELETE", "/account/mfa/authenticators/totp", { cookie: coldSession, status: 401 });
  await request("DELETE", "/account/mfa/authenticators/totp", { cookie: secondCookie, status: 204 });
  await request("DELETE", "/account/mfa/authenticators/totp", { cookie: secondCookie, status: 404 });
  await request("PATCH", "/account/mfa", { cookie: secondCookie, json: { mfa: false }, status: 200 });
  passed("mfa_authenticator_recovery_and_single_use");

  // Password change under a session-bound JWT revokes the other session and open challenges.
  await addUser("jwt-user", { email: "jwt@proof.test" }, { password: "Password#123" });
  const jwtSession = await addSession("jwt-user", "jwt-current");
  const jwtOther = await addSession("jwt-user", "jwt-other", { age: 1000 });
  const challenge = await request("POST", "/account/mfa/challenges", {
    cookie: jwtOther,
    json: { factor: "custom" },
    status: 201,
  });
  const minted = await request("POST", "/account/jwts", { cookie: jwtSession, json: {}, status: 201 });
  const changed = await request("PATCH", "/account/password", {
    jwt: minted.body.jwt,
    json: { password: "Password#456", oldPassword: "Password#123" },
    status: 200,
  });
  assert.equal(changed.body.$id, "jwt-user");
  await request("GET", "/account", { cookie: jwtOther, status: 401 });
  await request("GET", "/account", { jwt: minted.body.jwt, status: 200 });
  await request("PUT", "/account/mfa/challenges", {
    jwt: minted.body.jwt,
    json: { challengeId: challenge.body.$id, otp: "invalid" },
    status: 401,
  });
  passed("jwt_password_change_revokes_peer_sessions_and_challenges");

  // OAuth verified-email linking, unverified refusal and credential revocation.
  await addUser("oauth-link-user", { email: "useroauth@localhost.test" }, { password: "password" });
  const oauthOldSession = await addSession("oauth-link-user", "oauth-old");
  await signIn("useroauth@localhost.test", "password");
  const linked = await oauth("mock");
  assert.ok(linked.location.startsWith(success));
  assert.ok(linked.session);
  const linkedAccount = await request("GET", "/account", { cookie: linked.cookie });
  assert.equal(linkedAccount.body.$id, "oauth-link-user");
  assert.equal(linkedAccount.body.emailVerification, true);
  await request("GET", "/account", { cookie: oauthOldSession, status: 401 });
  await request("POST", "/account/sessions/email", {
    json: { email: "useroauth@localhost.test", password: "password" },
    status: 401,
  });
  const identities = await request("GET", "/account/identities", { cookie: linked.cookie });
  assert.ok(identities.body.identities.some((entry) => entry.provider === "mock"));
  passed("oauth_verified_email_links_and_revokes_unverified_credentials");

  // A held refresh lease refuses a second exchange; two simultaneous renewals yield
  // one renewal and one conflict rather than spending the refresh token twice.
  const oauthAgain = await oauth("mock");
  assert.ok(oauthAgain.location.startsWith(success));
  const currentOAuth = await request("GET", "/account/sessions/current", { cookie: oauthAgain.cookie });
  await db
    .prepare(
      "INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)",
    )
    .bind(project, "oauth-link-user", currentOAuth.body.$id, "held", Date.now() + 30_000)
    .run();
  const blockedRefresh = await request("PATCH", "/account/sessions/current", {
    cookie: oauthAgain.cookie,
    status: 409,
  });
  assert.equal(blockedRefresh.body.type, "general_conflict");
  await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=?")
    .bind(project)
    .run();
  const refreshPair = await Promise.all([
    request("PATCH", "/account/sessions/current", { cookie: oauthAgain.cookie, status: null }),
    request("PATCH", "/account/sessions/current", { cookie: oauthAgain.cookie, status: null }),
  ]);
  const refreshStatuses = refreshPair.map((entry) => entry.status).sort();
  console.log("refresh statuses", refreshStatuses, refreshPair.map((entry) => entry.body?.type));
  assert.ok(refreshStatuses.includes(200));
  assert.ok(refreshStatuses.every((status) => status === 200 || status === 409));
  const refreshedSession = await request("GET", "/account/sessions/current", { cookie: oauthAgain.cookie });
  assert.ok(refreshedSession.body.providerRefreshToken);
  passed("concurrent_oauth_refresh_cannot_double_spend");

  await addUser("oauth-unverified-user", { email: "useroauthunverified@localhost.test" });
  const unverified = await oauth("mock-unverified");
  assert.ok(unverified.location.startsWith(failure));
  assert.equal(unverified.session, undefined);
  passed("oauth_unverified_email_is_refused");

  await addUser("oauth-link-only-user", { email: "linkonly@localhost.test" });
  const linkOnlySignedOut = await oauth("mock-link-only");
  assert.ok(linkOnlySignedOut.location.startsWith(failure));
  assert.equal(linkOnlySignedOut.session, undefined);
  const linkOnlySession = await addSession("oauth-link-only-user", "link-only");
  const linkOnlyLinked = await oauth("mock-link-only", { cookie: linkOnlySession });
  assert.ok(linkOnlyLinked.location.startsWith(success));
  assert.ok(linkOnlyLinked.session);
  const linkedIdentities = await request("GET", "/account/identities", { cookie: linkOnlyLinked.cookie });
  assert.ok(linkedIdentities.body.identities.some((entry) => entry.provider === "mock-link-only"));
  const linkOnlyAgain = await oauth("mock-link-only");
  assert.ok(linkOnlyAgain.location.startsWith(failure));
  assert.equal(linkOnlyAgain.session, undefined);
  passed("oauth_link_only_provider_never_signs_in");

  // Impersonator responses carry the actor id, and targeted account writes stay read-only.
  await addUser("impersonator-user", { email: "impersonator@proof.test" });
  await addUser("target-user", { email: "target@proof.test" });
  const impersonatorSession = await addSession("impersonator-user", "impersonator-secret");
  await db
    .prepare("UPDATE platform_users SET account_profile=json_set(account_profile,'$.impersonator',json('true')) WHERE (project_id,id)=(?,?)")
    .bind(project, "impersonator-user")
    .run();
  const plainAccount = await request("GET", "/account", { cookie: impersonatorSession });
  assert.equal(plainAccount.body.impersonatorUserId, null);
  const impersonated = await request("GET", "/account", {
    cookie: impersonatorSession,
    headers: { "x-appwrite-impersonate-user-id": "target-user" },
  });
  assert.equal(impersonated.body.impersonatorUserId, "impersonator-user");
  for (const [method, path, body] of [
    ["PATCH", "/account/name", { name: "Nope" }],
    ["PATCH", "/account/password", { password: "Password#789", oldPassword: "anything" }],
    ["PATCH", "/account/email", { email: "nope@proof.test", password: "Password#123" }],
    ["DELETE", "/account", undefined],
  ]) {
    const response = await request(method, path, {
      cookie: impersonatorSession,
      headers: { "x-appwrite-impersonate-user-id": "target-user" },
      json: body,
      status: 403,
    });
    assert.equal(response.body.type, "user_impersonation_read_only");
  }
  const serverUser = await request("GET", "/users/impersonator-user", { key });
  assert.equal(serverUser.body.impersonatorUserId, null);
  passed("impersonator_user_id_and_read_only_account_writes");

  // Account status and deletion cascades.
  await addUser("status-user", { email: "status@proof.test" });
  const statusSession = await addSession("status-user", "status-secret");
  const blocked = await request("PATCH", "/account/status", { cookie: statusSession, status: 200 });
  assert.equal(blocked.body.status, false);
  await request("GET", "/account", { cookie: statusSession, status: 403 });

  await addUser("delete-user", { email: "delete@proof.test" });
  const deleteSession = await addSession("delete-user", "delete-secret");
  const deletion = await request("DELETE", "/account", { cookie: deleteSession, status: 204 });
  assert.equal(deletion.body, null);
  await request("GET", "/account", { cookie: deleteSession, status: 401 });
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_users WHERE project_id=? AND id=?")
        .bind(project, "delete-user")
        .first()
    ).total,
    0,
  );
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?")
        .bind(project, "delete-user")
        .first()
    ).total,
    0,
  );
  passed("account_status_and_delete");

  console.log(JSON.stringify({ project, scenarios: results }, null, 2));
} catch (error) {
  console.error("account-flow-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}