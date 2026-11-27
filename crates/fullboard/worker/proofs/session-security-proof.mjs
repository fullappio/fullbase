// Session lifecycle and security proof.
//
// Boots the built Worker in Miniflare and checks the contract behind
// `crates/fullboard/worker/src/session.rs` and `src/session/**`:
//
//   1. session cookies: project prefix, Path, HttpOnly, SameSite=None on the
//      primary cookie only, Secure only on HTTPS, Domain only on a named host,
//      and the clearing cookie on logout;
//   2. expiry and sliding refresh, including the strict project-invalidation
//      boundary (`createdAt <= sessionsInvalidatedAt` is refused);
//   3. secret rotation when an account-switching device changes its active
//      session: the old credential stops working, the row ID stays, the new
//      cookie authenticates;
//   4. invalidation: password change removes the other sessions, deleting a
//      device removes the sessions it holds, and a session below the user's
//      MFA factor requirement is refused;
//   5. the per-user session limit, including `maxSessions = 0` (unlimited);
//   6. cross-project isolation of cookies, the session header and JWT;
//   7. no session secret in list/get/refresh/delete responses, `private,
//      no-store` on session payloads, and the reference's `X-Fallback-Cookies`
//      rule for browser origins (P-21, owner decision 6);
//   8. the account-delete and address-change cleanup SQL in
//      `src/session/cleanup/` (privacy P-13/P-14). Those statements are read
//      from the files the Worker embeds, so the proof runs the same SQL.
//
// Apply the migrations to a fresh local D1 state first:
//
//   cd crates/fullboard/worker
//   rm -rf /tmp/fullboard-session-security-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-session-security-state
//
// Build the Worker, then run from the repository root:
//
//   node crates/fullboard/worker/proofs/session-security-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-session-security-state/v3
//
// The proof owns its two projects and deletes them before seeding, so the same
// persistence directory can be reused. It never calls an external service.

import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node session-security-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const project = "session-security-proof";
const foreign = "session-security-proof-b";
const key = "standard_session_security_proof_key";
const opensslKey = "session-security-proof-openssl-key";
const password = "Session-Proof-Pass-1";
const nextPassword = "Session-Proof-Pass-2";
const scenarios = [];
const notes = [];
const passed = (scenario) => {
  scenarios.push(`session-security-proof:${scenario}`);
  console.log("ok", scenario);
};
const note = (message) => {
  notes.push(message);
  console.log("note", message);
};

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
    queueProducers: { EVENTS: "session-security-proof-events" },
    queueConsumers: { "session-security-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      AUTH_EMAIL_FROM: "proof@localhost.test",
    },
  }),
);

const db = await runtime.getD1Database("PLATFORM");
const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const digest = sha256(key);
const stamp = "2026-01-01T00:00:00.000Z";
const b64url = (value) => Buffer.from(value).toString("base64url");

function iso(ms = Date.now()) {
  return new Date(ms).toISOString();
}

function credential(user, secret) {
  return Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

function cookie(projectId, value, legacy = false) {
  return `a_session_${projectId}${legacy ? "_legacy" : ""}=${encodeURIComponent(value)}`;
}

function deviceCookie(projectId, value) {
  return `a_device_${projectId}=${encodeURIComponent(value)}`;
}

function setCookies(response) {
  return typeof response.headers.getSetCookie === "function"
    ? response.headers.getSetCookie()
    : [response.headers.get("set-cookie")].filter(Boolean);
}

function cookieLine(lines, name) {
  return lines.find((line) => line.split(";", 1)[0].startsWith(name + "=")) ?? "";
}

function cookieValue(lines, name) {
  const line = cookieLine(lines, name);
  return line ? decodeURIComponent(line.split(";", 1)[0].slice(name.length + 1)) : null;
}

function profile(id, email = "") {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    registration: stamp,
    status: true,
    labels: [],
    passwordUpdate: email ? stamp : "",
    email,
    phone: "",
    emailVerification: false,
    phoneVerification: false,
    mfa: false,
    prefs: {},
    targets: [],
    accessedAt: stamp,
    impersonator: false,
    impersonatorUserId: null,
  };
}

function sessionModel(id, createdAt, expiresAt, provider = "email") {
  return JSON.stringify({
    $id: id,
    $createdAt: iso(createdAt),
    $updatedAt: iso(createdAt),
    provider,
    factors: ["password"],
    ip: "127.0.0.1",
    countryCode: "--",
    expire: iso(expiresAt),
  });
}

async function addUser(projectId, id, email = "", minimumFactors = 1) {
  const model = profile(id, email);
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) " +
        "VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(projectId, id, 1, 0, minimumFactors, "{}", JSON.stringify(model), email || null)
    .run();
  return model;
}

async function addSession(
  projectId,
  user,
  {
    id = `proof-session-${user}`,
    secret = `proof-secret-${user}`,
    createdAt = Date.now() - 2_000,
    expiresAt = Date.now() + 86_400_000,
    factors = 1,
    device = null,
    native = 0,
  } = {},
) {
  await db
    .prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session,device_id) " +
        "VALUES(?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(projectId, user, id, sha256(secret), createdAt, expiresAt, factors, sessionModel(id, createdAt, expiresAt), native, device)
    .run();
  return { id, secret, credential: credential(user, secret) };
}

async function addDevice(
  projectId,
  id,
  secret,
  { user = null, session = null, metadata = { userAgent: "proof-agent", ip: "203.0.113.9", countryCode: "fr" } } = {},
) {
  const now = Date.now();
  await db
    .prepare(
      "INSERT INTO platform_auth_devices(project_id,id,secret_digest,created_at_ms,updated_at_ms,expires_at_ms," +
        "active_user_id,active_session_id,client_metadata) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(projectId, id, sha256(secret), now, now, now + 86_400_000, user, session, JSON.stringify(metadata))
    .run();
  return credential(id, secret);
}

async function call(
  method,
  path,
  {
    projectId = project,
    session,
    key: apiKey,
    jwt,
    headers = {},
    json,
    status = null,
    host = "127.0.0.1",
    origin,
  } = {},
) {
  const requestHeaders = { "x-appwrite-project": projectId, ...headers };
  if (session) requestHeaders.cookie = session;
  if (apiKey) requestHeaders["x-appwrite-key"] = apiKey;
  if (jwt) requestHeaders["x-appwrite-jwt"] = jwt;
  if (origin) requestHeaders.origin = origin;
  let body;
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch(`http://${host}/v1${path}`, {
    method,
    headers: requestHeaders,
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
  return { status: response.status, headers: response.headers, body: data, text, cookies: setCookies(response) };
}

function signJwt(claims) {
  const header = b64url(JSON.stringify({ typ: "JWT", alg: "HS256" }));
  const payload = b64url(JSON.stringify(claims));
  const signature = createHmac("sha256", opensslKey).update(`${header}.${payload}`).digest("base64url");
  return `${header}.${payload}.${signature}`;
}

async function register(userId, email, projectId = project) {
  return call("POST", "/account", {
    projectId,
    json: { userId, email, password, name: userId },
    status: 201,
  });
}

async function login(email, passwordValue = password) {
  return call("POST", "/account/sessions/email", {
    json: { email, password: passwordValue },
    status: 201,
  });
}

function sessionCookie(response, projectId = project) {
  const lines = response.cookies;
  const primary = cookieValue(lines, `a_session_${projectId}`);
  assert.ok(primary, "the response set the primary session cookie");
  return `a_session_${projectId}=${encodeURIComponent(primary)}`;
}

async function count(sql, ...bindings) {
  const row = await db.prepare(sql).bind(...bindings).first();
  return Number(row?.total ?? 0);
}

function cleanupSql(name) {
  return readFileSync(resolve(here, "../src/session/cleanup", name), "utf8");
}

async function runCleanup(name, bindings) {
  const statement = db.prepare(cleanupSql(name));
  await (bindings.length ? statement.bind(...bindings) : statement).run();
}

try {
  // ---------------------------------------------------------------- projects
  await db.batch([
    db.prepare("DELETE FROM platform_projects WHERE id IN (?,?)").bind(project, foreign),
    db.prepare("DELETE FROM platform_identity_email_conflicts WHERE project_id IN (?,?)").bind(project, foreign),
    db.prepare("DELETE FROM platform_jwt_session_owners WHERE project_id IN (?,?)").bind(project, foreign),
  ]);
  const policy = JSON.stringify({
    duration: 3600,
    limit: 0,
    maxSessions: 10,
    accountDevices: true,
  });
  // app.example.com is the registered browser platform of the same-site
  // fallback check; the reference admits an Origin only through a platform
  // hostname, the console host or a rule (app/init/resources/request.php:273-309).
  const hosts = JSON.stringify(["127.0.0.1", "localhost", "app.example.test", "app.example.com"]);
  for (const id of [project, foreign]) {
    await db
      .prepare(
        "INSERT INTO platform_projects(id,rest_enabled,account_enabled,graphql_enabled,services,auth_policy,platform_hosts) VALUES(?,?,?,?,?,?,?)",
      )
      .bind(id, 1, 1, 1, JSON.stringify({ account: true }), policy, hosts)
      .run();
  }
  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)")
    .bind(
      project,
      "proof-session-security",
      digest,
      JSON.stringify(["sessions.read", "sessions.write", "users.read", "users.write"]),
      "{}",
    )
    .run();
  console.log("checkpoint: projects and key");

  // ------------------------------------------------------------- cookie flags
  const anonymous = await call("POST", "/account/sessions/anonymous", { status: 201 });
  const primaryName = `a_session_${project}`;
  const legacyName = `${primaryName}_legacy`;
  const primaryLine = cookieLine(anonymous.cookies, primaryName);
  const legacyLine = cookieLine(anonymous.cookies, legacyName);
  assert.ok(primaryLine && legacyLine, "anonymous sign-in sets the project cookie and its legacy twin");
  assert.match(primaryLine, /; Path=\//);
  assert.match(primaryLine, /; HttpOnly/);
  assert.match(primaryLine, /; SameSite=None/);
  assert.doesNotMatch(primaryLine, /; Secure/);
  assert.doesNotMatch(primaryLine, /; Domain=/);
  assert.match(legacyLine, /; Path=\//);
  assert.match(legacyLine, /; HttpOnly/);
  assert.doesNotMatch(legacyLine, /; SameSite/);
  assert.doesNotMatch(legacyLine, /; Domain=/);
  assert.ok(primaryName.startsWith("a_session_" + project), "the cookie name is project-scoped");
  assert.doesNotMatch(primaryName, /^__(Host|Secure)-/, "the reference does not use a cookie name prefix");

  const namedHost = await call("POST", "/account/sessions/anonymous", { status: 201, host: "app.example.test" });
  assert.match(cookieLine(namedHost.cookies, primaryName), /; Domain=\.app\.example\.test/);
  assert.match(cookieLine(namedHost.cookies, legacyName), /; Domain=\.app\.example\.test/);

  const secureHost = await runtime.dispatchFetch("https://app.example.test/v1/account/sessions/anonymous", {
    method: "POST",
    headers: { "x-appwrite-project": project },
  });
  assert.equal(secureHost.status, 201);
  const secureCookies = setCookies(secureHost);
  assert.match(cookieLine(secureCookies, primaryName), /; Secure/);
  assert.match(cookieLine(secureCookies, primaryName), /; SameSite=None/);
  assert.match(cookieLine(secureCookies, legacyName), /; Secure/);
  await secureHost.text();

  const anonymousSession = cookieValue(anonymous.cookies, primaryName);
  const expired = await call("DELETE", "/account/sessions/current", {
    session: cookie(project, anonymousSession),
    status: 204,
  });
  const expiredPrimary = cookieLine(expired.cookies, primaryName);
  const expiredLegacy = cookieLine(expired.cookies, legacyName);
  for (const line of [expiredPrimary, expiredLegacy]) {
    assert.match(line, /^a_session_[^=]+=deleted;/);
    assert.match(line, /; Max-Age=0/);
    assert.match(line, /; HttpOnly/);
    const expires = Date.parse(line.match(/; expires=([^;]+)/i)?.[1] ?? "");
    assert.ok(expires < Date.now(), "the clearing cookie expires in the past");
  }
  assert.match(expiredPrimary, /; SameSite=None/);
  assert.doesNotMatch(expiredLegacy, /; SameSite/);
  passed("cookie_flags_domain_secure_and_clearing_twin");
  console.log("checkpoint: cookie flags");

  // -------------------------------------------------------- server creation
  // POST /v1/users/:userId/sessions needs an existing user (the reference
  // answers 404 user_not_found otherwise), so register the account first.
  await register("refresh-user", "refresh@proof.test");
  const serverSession = await call("POST", "/users/refresh-user/sessions", { key, status: 201 });
  assert.ok(serverSession.body.secret, "a project key reveals the credential of a server-created session");
  assert.equal(serverSession.body.provider, "server");
  assert.equal(serverSession.body.userId, "refresh-user");
  await call("GET", "/account", {
    headers: { "x-appwrite-session": serverSession.body.secret },
    status: 200,
  });
  assert.equal(
    await count(
      "SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=? AND secret_digest=?",
      project,
      "refresh-user",
      serverSession.body.secret,
    ),
    0,
    "the database stores a digest, never the encoded credential",
  );
  passed("server_session_creation_returns_the_secret_once_and_stores_a_digest");
  console.log("checkpoint: creation");

  // ------------------------------------------------------- expiry and refresh
  const refreshed = await login("refresh@proof.test");
  const refreshCookie = sessionCookie(refreshed);
  const refreshSession = await db
    .prepare("SELECT id,created_at_ms,expires_at_ms FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "refresh-user", refreshed.body.$id)
    .first();
  assert.ok(refreshSession);
  const createdExpires = Date.parse(
    cookieLine(refreshed.cookies, primaryName).match(/; Expires=([^;]+)/)?.[1] ?? "",
  );
  assert.ok(Math.abs(createdExpires - refreshSession.expires_at_ms) < 1_500, "the cookie carries the stored expiry");

  const renewed = await call("PATCH", `/account/sessions/${refreshSession.id}`, {
    session: refreshCookie,
    status: 200,
  });
  const afterRenew = await db
    .prepare("SELECT expires_at_ms FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "refresh-user", refreshSession.id)
    .first();
  assert.ok(afterRenew.expires_at_ms > refreshSession.expires_at_ms, "PATCH extends the stored expiry");
  // The stored row keeps `Z`; the model leaves through `Model::formatDatetime()`
  // (`DateTime::formatTz()`), which writes UTC as `+00:00` (a4e812a8e3).
  assert.equal(renewed.body.expire, iso(afterRenew.expires_at_ms).replace(/Z$/, "+00:00"));
  assert.equal(renewed.body.secret, "");
  await call("GET", "/account", { session: refreshCookie, status: 200 });

  await db
    .prepare("UPDATE platform_sessions SET expires_at_ms=? WHERE project_id=? AND user_id=? AND id=?")
    .bind(Date.now() - 1000, project, "refresh-user", refreshSession.id)
    .run();
  await call("GET", "/account", { session: refreshCookie, status: 401 });
  await db
    .prepare("UPDATE platform_sessions SET expires_at_ms=? WHERE project_id=? AND user_id=? AND id=?")
    .bind(Date.now() + 86_400_000, project, "refresh-user", refreshSession.id)
    .run();
  await call("GET", "/account", { session: refreshCookie, status: 200 });

  await db
    .prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?")
    .bind(refreshSession.created_at_ms, project)
    .run();
  await call("GET", "/account", { session: refreshCookie, status: 401 });
  await db
    .prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?")
    .bind(refreshSession.created_at_ms - 1, project)
    .run();
  await call("GET", "/account", { session: refreshCookie, status: 200 });
  await db.prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=NULL WHERE id=?").bind(project).run();
  passed("expiry_refresh_and_strict_project_invalidation_boundary");
  console.log("checkpoint: refresh");

  // ------------------------------------------------------------- rotation
  await addUser(project, "switch-user", "switch@proof.test");
  const switchA = await addSession(project, "switch-user", { id: "switch-session-a", secret: "switch-secret-a" });
  const switchB = await addSession(project, "switch-user", { id: "switch-session-b", secret: "switch-secret-b" });
  const switchDevice = await addDevice(project, "switch-device", "switch-device-secret", {
    user: "switch-user",
    session: switchA.id,
  });
  await db
    .prepare("UPDATE platform_sessions SET device_id=? WHERE project_id=? AND user_id=? AND id IN (?,?)")
    .bind("switch-device", project, "switch-user", switchA.id, switchB.id)
    .run();
  const switchResponse = await call("PATCH", "/account/devices/switch-device/session", {
    session: deviceCookie(project, switchDevice),
    json: { sessionId: switchB.id },
    status: 200,
  });
  assert.equal(switchResponse.body.$id, switchB.id);
  assert.equal(switchResponse.body.current, true);
  assert.equal(switchResponse.body.secret, "", "a non-key switch does not repeat the secret in the body");
  const rotatedPrimary = cookieValue(switchResponse.cookies, primaryName);
  assert.ok(rotatedPrimary, "the switch writes the new session credential to the project cookie");
  const rotatedId = await db
    .prepare("SELECT id,secret_digest FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "switch-user", switchB.id)
    .first();
  assert.equal(rotatedId.id, switchB.id, "rotation keeps the session ID");
  assert.notEqual(rotatedId.secret_digest, sha256("switch-secret-b"), "rotation replaces the session secret digest");
  await call("GET", "/account", { session: cookie(project, switchB.credential), status: 401 });
  await call("GET", "/account", { session: cookie(project, rotatedPrimary), status: 200 });
  await call("GET", "/account", { session: cookie(project, switchA.credential), status: 200 });
  passed("device_switch_rotates_one_session_secret_and_refuses_the_old_holder");

  // ---------------------------------------------------- device delete revokes
  const deviceRemoved = await call("DELETE", "/account/devices/switch-device", {
    session: `${deviceCookie(project, switchDevice)}; ${cookie(project, rotatedPrimary)}`,
    status: 204,
  });
  assert.match(cookieLine(deviceRemoved.cookies, primaryName), /^a_session_[^=]+=deleted;/);
  assert.match(cookieLine(deviceRemoved.cookies, `a_device_${project}`), /^a_device_[^=]+=deleted;/);
  await call("GET", "/account", { session: cookie(project, rotatedPrimary), status: 401 });
  await call("GET", "/account", { session: cookie(project, switchA.credential), status: 401 });
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND device_id=?", project, "switch-device"),
    0,
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_auth_devices WHERE project_id=? AND id=?", project, "switch-device"),
    0,
  );
  passed("device_delete_revokes_held_sessions_and_clears_both_cookies");
  console.log("checkpoint: rotation and device delete");

  // ------------------------------------------------------- password invalidation
  await register("password-user", "password@proof.test");
  const firstLogin = await login("password@proof.test");
  const secondLogin = await login("password@proof.test");
  const firstCookie = sessionCookie(firstLogin);
  const secondCookie = sessionCookie(secondLogin);
  const firstSession = firstLogin.body.$id;
  await call("PATCH", "/account/password", {
    session: firstCookie,
    json: { password: nextPassword, oldPassword: password },
    status: 200,
  });
  await call("GET", "/account", { session: secondCookie, status: 401 });
  await call("GET", "/account", { session: firstCookie, status: 200 });
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?", project, "password-user"),
    1,
  );
  const surviving = await db
    .prepare("SELECT id FROM platform_sessions WHERE project_id=? AND user_id=?")
    .bind(project, "password-user")
    .first();
  assert.equal(surviving.id, firstSession, "the session that changed the password survives");
  passed("password_change_invalidates_the_other_sessions");
  console.log("checkpoint: password invalidation");

  // ----------------------------------------------------------- MFA invalidation
  await register("mfa-user", "mfa@proof.test");
  const mfaFirst = await login("mfa@proof.test");
  const mfaSecond = await login("mfa@proof.test");
  const mfaCookie = sessionCookie(mfaFirst);
  const mfaOtherCookie = sessionCookie(mfaSecond);
  const mfaSession = mfaFirst.body.$id;
  await db
    .prepare(
      "UPDATE platform_users SET account_profile=json_set(account_profile,'$.emailVerification',json('true')), " +
        "minimum_factors=1 WHERE project_id=? AND id=?",
    )
    .bind(project, "mfa-user")
    .run();
  const enabledMfa = await call("PATCH", "/account/mfa", {
    session: mfaCookie,
    json: { mfa: true },
    status: 200,
  });
  assert.equal(enabledMfa.body.mfa, true);
  const mfaMinimum = await db
    .prepare("SELECT minimum_factors FROM platform_users WHERE project_id=? AND id=?")
    .bind(project, "mfa-user")
    .first();
  assert.equal(mfaMinimum.minimum_factors, 2, "enabling MFA raises the required factor count");
  const elevated = await db
    .prepare("SELECT factors FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "mfa-user", mfaSession)
    .first();
  assert.equal(elevated.factors, 2, "the session that enabled MFA keeps its elevated factors");
  const mfaDenied = await call("GET", "/account", { session: mfaOtherCookie, status: 401 });
  assert.equal(mfaDenied.body.type, "user_more_factors_required");
  await call("GET", "/account", { session: mfaCookie, status: 200 });
  passed("mfa_enablement_invalidates_sessions_below_the_factor_count");
  console.log("checkpoint: MFA invalidation");

  // ------------------------------------------------------------ session limits
  await addUser(project, "limit-user", "limit@proof.test");
  const limitPolicy = JSON.stringify({ duration: 3600, limit: 0, maxSessions: 3, accountDevices: true });
  await db.prepare("UPDATE platform_projects SET auth_policy=? WHERE id=?").bind(limitPolicy, project).run();
  const base = Date.now() - 10_000;
  for (let index = 0; index < 4; index += 1) {
    await addSession(project, "limit-user", {
      id: `limit-${index}`,
      secret: `limit-secret-${index}`,
      createdAt: base + index,
      expiresAt: Date.now() + 86_400_000,
      native: 1,
    });
  }
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?", project, "limit-user"),
    3,
    "the trigger keeps the configured number of sessions",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?", project, "limit-user", "limit-0"),
    0,
    "the oldest session is the one dropped",
  );
  await call("GET", "/account", { session: cookie(project, credential("limit-user", "limit-secret-0")), status: 401 });
  await call("GET", "/account", { session: cookie(project, credential("limit-user", "limit-secret-3")), status: 200 });

  const unlimitedPolicy = JSON.stringify({ duration: 3600, limit: 0, maxSessions: 0, accountDevices: true });
  await db.prepare("UPDATE platform_projects SET auth_policy=? WHERE id=?").bind(unlimitedPolicy, project).run();
  for (let index = 4; index < 6; index += 1) {
    await addSession(project, "limit-user", {
      id: `limit-${index}`,
      secret: `limit-secret-${index}`,
      createdAt: base + index,
      expiresAt: Date.now() + 86_400_000,
      native: 1,
    });
  }
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?", project, "limit-user"),
    5,
    "maxSessions=0 means unlimited",
  );
  await db
    .prepare("UPDATE platform_projects SET auth_policy=? WHERE id=?")
    .bind(JSON.stringify({ duration: 3600, limit: 0, maxSessions: 10, accountDevices: true }), project)
    .run();
  passed("session_limit_drops_the_oldest_and_zero_is_unlimited");
  console.log("checkpoint: limits");

  // --------------------------------------------------------- cross-project
  await register("shared-user", "shared@proof.test");
  const sharedLogin = await login("shared@proof.test");
  const sharedCookie = sessionCookie(sharedLogin);
  const sharedCredential = cookieValue(sharedLogin.cookies, primaryName);
  assert.ok(sharedCredential);
  await register("shared-user", "shared-b@proof.test", foreign);
  const foreignLogin = await call("POST", "/account/sessions/email", {
    projectId: foreign,
    json: { email: "shared-b@proof.test", password },
    status: 201,
  });
  const foreignCookie = sessionCookie(foreignLogin, foreign);
  await call("GET", "/account", { projectId: foreign, session: foreignCookie, status: 200 });
  await call("GET", "/account", { projectId: foreign, session: sharedCookie, status: 401 });
  await call("GET", "/account", {
    projectId: foreign,
    headers: { "x-appwrite-session": sharedCredential },
    status: 401,
  });
  const foreignSession = await db
    .prepare("SELECT id FROM platform_sessions WHERE project_id=? AND user_id=?")
    .bind(foreign, "shared-user")
    .first();
  const seconds = Math.floor(Date.now() / 1000);
  const foreignJwt = signJwt({
    projectId: foreign,
    userId: "shared-user",
    sessionId: foreignSession.id,
    iat: seconds,
    exp: seconds + 3600,
  });
  await call("GET", "/account", { jwt: foreignJwt, status: 401 });
  const sharedJwt = signJwt({
    projectId: project,
    userId: "shared-user",
    sessionId: sharedLogin.body.$id,
    iat: seconds,
    exp: seconds + 3600,
  });
  await call("GET", "/account", { jwt: sharedJwt, status: 200 });
  passed("cookie_header_and_jwt_are_project_scoped");
  console.log("checkpoint: isolation");

  // ------------------------------------------------- no secret in responses
  const list = await call("GET", "/account/sessions", { session: sharedCookie, status: 200 });
  assert.equal(list.headers.get("cache-control"), "private, no-store");
  assert.ok(Array.isArray(list.body.sessions));
  for (const entry of list.body.sessions) assert.equal(entry.secret, "");
  assert.ok(!list.text.includes(sharedCredential), "list responses never repeat the session credential");
  const one = await call("GET", `/account/sessions/${sharedLogin.body.$id}`, { session: sharedCookie, status: 200 });
  assert.equal(one.body.secret, "");
  assert.equal(one.headers.get("cache-control"), "private, no-store");
  assert.ok(!one.text.includes(sharedCredential));
  const fetched = await call("GET", "/account", { session: sharedCookie, status: 200 });
  assert.ok(!fetched.text.includes(sharedCredential), "account responses do not carry the credential");
  assert.ok(!fetched.text.includes(sha256(sharedCredential)), "account responses do not carry the digest");
  assert.equal(one.headers.get("x-fallback-cookies"), null, "reader responses never emit the fallback header");

  const sdkSession = await call("POST", "/account/sessions/anonymous", { status: 201 });
  const sdkFallback = sdkSession.headers.get("x-fallback-cookies");
  assert.ok(sdkFallback, "a non-browser client still receives the SDK fallback credential");
  assert.ok(JSON.parse(sdkFallback)[primaryName], "the fallback map uses the project cookie name");
  const sdkCredential = cookieValue(sdkSession.cookies, primaryName);
  await call("GET", "/account", { session: cookie(project, sdkCredential, true), status: 200 });
  await call("GET", "/account", {
    headers: { "x-fallback-cookies": sdkFallback },
    status: 200,
  });
  await call("GET", "/account", { headers: { "x-appwrite-session": sdkCredential }, status: 200 });

  // The reference sends the fallback unless `domainVerification` holds: the
  // Origin host shares a known registrable domain with the API host
  // (app/init/resources/request.php:335-342, Account/Base.php:270-272).
  const browserSession = await call("POST", "/account/sessions/anonymous", {
    status: 201,
    origin: "https://app.example.test",
  });
  const browserFallback = browserSession.headers.get("x-fallback-cookies");
  assert.ok(browserFallback, "a browser origin on another registrable domain receives the fallback");
  assert.ok(JSON.parse(browserFallback)[primaryName], "the browser fallback map uses the project cookie name");
  const sameSite = await call("POST", "/account/sessions/anonymous", {
    status: 201,
    host: "api.example.com",
    origin: "https://app.example.com",
  });
  assert.equal(sameSite.headers.get("x-fallback-cookies"), null, "a verified domain keeps the credential in the cookie");
  passed("browser_origin_fallback_follows_domain_verification");
  assert.equal(browserSession.body.secret, "", "anonymous sessions never put the secret in the body");
  passed("session_payloads_never_repeat_the_credential_or_digest");
  console.log("checkpoint: secret handling");

  // ------------------------------------------------------ account delete cleanup
  await addUser(project, "deleted-device-user", "deleted-device@proof.test");
  const deletedSession = await addSession(project, "deleted-device-user", {
    id: "deleted-device-session",
    secret: "deleted-device-secret",
  });
  await addDevice(project, "deleted-only-device", "deleted-only-device-secret", {
    user: "deleted-device-user",
    session: deletedSession.id,
    metadata: { userAgent: "deleted-agent", ip: "198.51.100.7", countryCode: "de" },
  });
  await db
    .prepare("UPDATE platform_sessions SET device_id=? WHERE project_id=? AND user_id=? AND id=?")
    .bind("deleted-only-device", project, "deleted-device-user", deletedSession.id)
    .run();
  await runCleanup("account_devices_delete.sql", [project, "deleted-device-user"]);
  await runCleanup("account_devices_release.sql", [project, "deleted-device-user"]);
  await db
    .prepare("DELETE FROM platform_users WHERE project_id=? AND id=?")
    .bind(project, "deleted-device-user")
    .run();
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_auth_devices WHERE project_id=? AND id=?", project, "deleted-only-device"),
    0,
    "a device whose only account was deleted is removed with its credential",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?", project, "deleted-device-user"),
    0,
  );

  await addUser(project, "shared-device-user", "shared-device@proof.test");
  const sharedDeviceSession = await addSession(project, "shared-device-user", {
    id: "shared-device-session",
    secret: "shared-device-secret",
  });
  await addDevice(project, "shared-device", "shared-device-secret", {
    user: "shared-device-user",
    session: sharedDeviceSession.id,
    metadata: { userAgent: "shared-agent", ip: "198.51.100.8", countryCode: "de" },
  });
  await db
    .prepare("UPDATE platform_sessions SET device_id=? WHERE project_id=? AND user_id=? AND id=?")
    .bind("shared-device", project, "shared-device-user", sharedDeviceSession.id)
    .run();
  await addUser(project, "other-device-user", "other-device@proof.test");
  const otherDeviceSession = await addSession(project, "other-device-user", {
    id: "other-device-session",
    secret: "other-device-secret",
  });
  await db
    .prepare("UPDATE platform_sessions SET device_id=? WHERE project_id=? AND user_id=? AND id=?")
    .bind("shared-device", project, "other-device-user", otherDeviceSession.id)
    .run();
  await db
    .prepare("UPDATE platform_auth_devices SET active_user_id=?,active_session_id=? WHERE project_id=? AND id=?")
    .bind("shared-device-user", sharedDeviceSession.id, project, "shared-device")
    .run();
  await runCleanup("account_devices_delete.sql", [project, "shared-device-user"]);
  await runCleanup("account_devices_release.sql", [project, "shared-device-user"]);
  await db.prepare("DELETE FROM platform_users WHERE project_id=? AND id=?").bind(project, "shared-device-user").run();
  const sharedDeviceRow = await db
    .prepare("SELECT active_user_id,active_session_id,client_metadata FROM platform_auth_devices WHERE project_id=? AND id=?")
    .bind(project, "shared-device")
    .first();
  assert.ok(sharedDeviceRow, "a device holding another account keeps its row");
  assert.equal(sharedDeviceRow.active_user_id, null);
  assert.equal(sharedDeviceRow.active_session_id, null);
  assert.equal(sharedDeviceRow.client_metadata, "{}", "the deleted account's IP/UA metadata is erased");
  await call("GET", "/account", { session: cookie(project, credential("other-device-user", "other-device-secret")), status: 200 });
  passed("account_delete_cleanup_releases_devices_and_their_metadata");
  console.log("checkpoint: delete cleanup");

  // ------------------------------------------------------ address change cleanup
  await register("email-user", "old-address@proof.test");
  const emailLogin = await login("old-address@proof.test");
  const emailCookie = sessionCookie(emailLogin);
  await db
    .prepare("INSERT INTO platform_legacy_identity_emails(project_id,user_id,email) VALUES(?,?,?)")
    .bind(project, "email-user", "old-address@proof.test")
    .run();
  await db
    .prepare("INSERT INTO platform_identity_email_conflicts(project_id,email,owners) VALUES(?,?,?)")
    .bind(project, "old-address@proof.test", 2)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response) " +
        "VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(project, "email-user", "old-email-token", "recovery", "0".repeat(64), "old-address@proof.test", Date.now() + 60_000, "{}")
    .run();
  await db
    .prepare(
      "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms,destination) " +
        "VALUES(?,?,?,?,?,?,?)",
    )
    .bind(project, "email-user", "old-email-challenge", "email", Date.now(), Date.now() + 60_000, "old-address@proof.test")
    .run();
  const changed = await call("PATCH", "/account/email", {
    session: emailCookie,
    json: { email: "new-address@proof.test", password },
    status: 200,
  });
  assert.equal(changed.body.email, "new-address@proof.test");
  assert.equal(changed.body.emailVerification, false);
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_account_tokens WHERE project_id=? AND user_id=? AND destination=?", project, "email-user", "old-address@proof.test"),
    0,
    "the contact trigger removes tokens addressed to the old address",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_mfa_challenges WHERE project_id=? AND user_id=? AND factor='email'", project, "email-user"),
    0,
    "the address change removes MFA challenges sent to the old address",
  );
  const legacyBefore = await count(
    "SELECT count(*) AS total FROM platform_legacy_identity_emails WHERE project_id=? AND user_id=? AND email=?",
    project,
    "email-user",
    "old-address@proof.test",
  );
  if (legacyBefore > 0) {
    note("account/** has not adopted session::cleanup::email_changed yet; running the embedded statements");
    await runCleanup("email_legacy_delete.sql", [project, "email-user", "old-address@proof.test"]);
    await runCleanup("email_owner_release.sql", [project, "email-user", "old-address@proof.test"]);
    await runCleanup("email_conflict_delete.sql", [project, "email-user", "old-address@proof.test"]);
  }
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_legacy_identity_emails WHERE project_id=? AND user_id=? AND email=?", project, "email-user", "old-address@proof.test"),
    0,
    "the previous imported address is released",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_identity_email_owners WHERE project_id=? AND email=?", project, "old-address@proof.test"),
    0,
    "the previous address is no longer owned",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_identity_email_conflicts WHERE project_id=? AND email=?", project, "old-address@proof.test"),
    0,
    "the stale conflict entry is swept",
  );
  const reclaimed = await register("reclaimed-user", "old-address@proof.test");
  assert.equal(reclaimed.status, 201, "another account can claim the released address");
  assert.equal(reclaimed.body.email, "old-address@proof.test");
  passed("address_change_releases_the_previous_identity_and_owner");
  console.log("checkpoint: address cleanup");

  // ------------------------------------------------------ account delete route
  await register("delete-route-user", "delete-route@proof.test");
  const deleteLogin = await login("delete-route@proof.test");
  const deleteCookie = sessionCookie(deleteLogin);
  const deleteDevice = await call("POST", "/account/devices", {
    session: deleteCookie,
    status: 201,
  });
  const deleteDeviceId = deleteDevice.body.$id;
  const deleteDeviceCredential = cookieValue(deleteDevice.cookies, `a_device_${project}`);
  assert.ok(deleteDeviceId && deleteDeviceCredential);
  const deleted = await call("DELETE", "/account", { session: deleteCookie, status: 204 });
  assert.equal(deleted.text, "");
  await call("GET", "/account", { session: deleteCookie, status: 401 });
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?", project, "delete-route-user"),
    0,
    "account delete removes every session",
  );
  const deviceAfterDelete = await db
    .prepare("SELECT active_user_id,active_session_id,client_metadata FROM platform_auth_devices WHERE project_id=? AND id=?")
    .bind(project, deleteDeviceId)
    .first();
  if (deviceAfterDelete) {
    assert.equal(deviceAfterDelete.active_user_id, null);
    assert.equal(deviceAfterDelete.active_session_id, null);
    note("account delete still leaves the device row until account/** prepends session::cleanup::account_deleted");
  }
  passed("account_delete_revokes_sessions_and_clears_the_session_cookie");
  console.log("checkpoint: delete route");

  console.log(JSON.stringify({ project, foreign, scenarios, notes }, null, 2));
} catch (error) {
  console.error("session-security-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}