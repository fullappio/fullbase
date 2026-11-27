// Usage:
//   node crates/fullboard/migration/fixtures/session-lifecycle-proof.mjs \
//     crates/fullboard/worker/build /tmp/session-proof-data \
//     target/debug/fullboard-migration
//
// The proof loads the OAuth-capable `account-proof` project through the real
// `projects-sql` importer, adds a second bare project, then drives the Worker
// bundle with Miniflare. It covers:
//   - session creation through `POST /v1/users/:userId/sessions`, then use via
//     the project cookie, the `_legacy` cookie, `x-appwrite-session` and
//     `X-Fallback-Cookies`;
//   - cookie attributes (Path, HttpOnly, SameSite, Secure, Domain) and the
//     empty-value deletion cookie with `Max-Age=0`;
//   - expiry and the `sessionsInvalidatedAt` boundary (`createdAt <= invalidated`
//     is refused, `createdAt > invalidated` is accepted);
//   - logout/replay of the cookie and the header, and a deleted user's session;
//   - project bulk invalidation through `DELETE /v1/project/sessions`, including
//     a session created after the invalidation still working;
//   - cross-project refusal of a foreign credential and a foreign project id;
//   - project-bound, sessionless and legacy JWTs, including an ambiguous session
//     id held by two projects (the owner table must refuse it for both token
//     shapes) and a deleted user's token;
//   - session renewal and the `platform_session_refresh` rotation lease: an
//     active lease refuses a second rotation, the wrong nonce cannot release it,
//     the matching nonce can, and an expired lease can be reclaimed;
//   - OAuth provider-token rotation through `PATCH /v1/account/sessions/:id`,
//     proving the sealed credentials change, the response no longer carries the
//     provider tokens, and the lease is released.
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
    "Usage: node session-lifecycle-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "account-proof";
const foreign = "session-proof-b";
const key = "standard_session_proof_full";
const opensslKey = "session-proof-openssl-key";
const success = "http://localhost/v1/mock/tests/general/oauth2/success";
const failure = "http://localhost/v1/mock/tests/general/oauth2/failure";
const results = [];
const passed = (scenario) => {
  results.push({ id: "session-lifecycle-proof:" + scenario, status: "passed" });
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
    queueProducers: { EVENTS: "session-proof-events" },
    queueConsumers: { "session-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_SMS_PROVIDER: "mock",
      AUTH_EMAIL_FROM: "proof@localhost.test",
      _APP_CONSOLE_URL: "http://localhost",
    },
  }),
);

function splitSql(text) {
  const statements = [];
  let buffer = "";
  let quote = false;
  let lineComment = false;
  let blockComment = false;
  let trigger = false;
  let triggerEnd = false;
  let caseDepth = 0;
  let word = "";
  const flushWord = () => {
    if (!word) return;
    const upper = word.toUpperCase();
    if (upper === "BEGIN" && /^\s*CREATE\s+(TEMP\s+)?TRIGGER\b/i.test(buffer)) trigger = true;
    if (upper === "CASE") caseDepth += 1;
    else if (upper === "END") {
      if (caseDepth > 0) caseDepth -= 1;
      else if (trigger) triggerEnd = true;
    }
    word = "";
  };
  for (let index = 0; index < text.length; index += 1) {
    const character = text[index];
    const next = text[index + 1];
    if (lineComment) {
      if (character === "\n") lineComment = false;
      continue;
    }
    if (blockComment) {
      if (character === "*" && next === "/") {
        blockComment = false;
        index += 1;
      }
      continue;
    }
    if (quote) {
      buffer += character;
      if (character === "'" && next === "'") {
        buffer += next;
        index += 1;
      } else if (character === "'") {
        quote = false;
      }
      continue;
    }
    if (character === "-" && next === "-") {
      lineComment = true;
      index += 1;
      continue;
    }
    if (character === "/" && next === "*") {
      blockComment = true;
      index += 1;
      continue;
    }
    if (character === "'") {
      flushWord();
      quote = true;
      buffer += character;
      continue;
    }
    if (/[A-Za-z0-9_$]/.test(character)) {
      word += character;
      buffer += character;
      continue;
    }
    flushWord();
    buffer += character;
    if (character !== ";") continue;
    if (!trigger && /^\s*CREATE\s+(TEMP\s+)?TRIGGER\b/i.test(buffer)) {
      trigger = true;
      continue;
    }
    if (trigger && !triggerEnd) continue;
    const statement = buffer.trim();
    if (statement) statements.push(statement);
    buffer = "";
    trigger = false;
    triggerEnd = false;
    caseDepth = 0;
  }
  const tail = buffer.trim();
  if (tail) statements.push(tail);
  return statements;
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

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const digest = sha256(key);
const stamp = "2026-01-01T00:00:00.000Z";

let db;

function iso(ms = Date.now()) {
  return new Date(ms).toISOString();
}

function profile(id, { name = id, email = "" } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name,
    registration: stamp,
    status: true,
    labels: [],
    passwordUpdate: "",
    email,
    phone: "",
    emailVerification: false,
    phoneVerification: false,
    mfa: false,
    prefs: {},
    targets: [],
    accessedAt: stamp,
    impersonator: false,
  };
}

async function addUser(projectId, id, email = "") {
  const value = profile(id, { email });
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile," +
        "membership_roles,email) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(projectId, id, 1, 0, 1, "{}", JSON.stringify(value), "[]", email || null)
    .run();
  return value;
}

async function addSession(
  projectId,
  user,
  { id, secret, createdAt = Date.now() - 2000, expiresAt = Date.now() + 86_400_000, factors = 1, response } = {},
) {
  const sessionId = id || `${user}-session-${secret.slice(0, 10)}`;
  const model =
    response ||
    JSON.stringify({
      $id: sessionId,
      $createdAt: iso(createdAt),
      $updatedAt: iso(createdAt),
      provider: "email",
      factors: ["password"],
      ip: "127.0.0.1",
      countryCode: "--",
      expire: iso(expiresAt),
    });
  await db
    .prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session) " +
        "VALUES(?,?,?,?,?,?,?,?,0)",
    )
    .bind(projectId, user, sessionId, sha256(secret), createdAt, expiresAt, factors, model)
    .run();
  return { sessionId, credential: Buffer.from(JSON.stringify({ id: user, secret })).toString("base64") };
}

function cookie(projectId, encoded, legacy = false) {
  return `a_session_${projectId}${legacy ? "_legacy" : ""}=${encodeURIComponent(encoded)}`;
}

function setCookies(response) {
  return typeof response.headers.getSetCookie === "function"
    ? response.headers.getSetCookie()
    : [response.headers.get("set-cookie")].filter(Boolean);
}

function cookieValue(lines, name) {
  const line = lines.find((entry) => entry.split(";", 1)[0].startsWith(name + "="));
  return line ? line.split(";", 1)[0].slice(name.length + 1) : null;
}

async function request(method, path, { projectId = project, cookie: sessionCookie, key: apiKey, jwt, headers = {}, json, status = 200, host = "127.0.0.1" } = {}) {
  const requestHeaders = { "x-appwrite-project": projectId, ...headers };
  if (sessionCookie) requestHeaders.cookie = sessionCookie;
  if (apiKey) requestHeaders["x-appwrite-key"] = apiKey;
  if (jwt) requestHeaders["x-appwrite-jwt"] = jwt;
  let body;
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch(`http://${host}/v1` + path, {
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

const b64url = (value) => Buffer.from(value).toString("base64url");
function signJwt(claims) {
  const header = b64url(JSON.stringify({ typ: "JWT", alg: "HS256" }));
  const payload = b64url(JSON.stringify(claims));
  const signature = createHmac("sha256", opensslKey).update(`${header}.${payload}`).digest("base64url");
  return `${header}.${payload}.${signature}`;
}

async function oauth(provider) {
  const start = await request(
    "GET",
    `/account/sessions/oauth2/${provider}?project=${project}&success=${encodeURIComponent(success)}&failure=${encodeURIComponent(failure)}&state=proof`,
    { status: 301 },
  );
  const jar = new Map();
  for (const line of start.cookies) {
    const pair = line.split(";", 1)[0];
    const index = pair.indexOf("=");
    jar.set(pair.slice(0, index), pair.slice(index + 1));
  }
  const cookieHeader = [...jar].map(([name, value]) => `${name}=${value}`).join("; ");
  const authorize = await runtime.dispatchFetch(start.headers.get("location"), { headers: { cookie: cookieHeader }, redirect: "manual" });
  assert.equal(authorize.status, 301);
  for (const line of setCookies(authorize)) {
    const pair = line.split(";", 1)[0];
    const index = pair.indexOf("=");
    if (index > 0) jar.set(pair.slice(0, index), pair.slice(index + 1));
  }
  const callback = await runtime.dispatchFetch(authorize.headers.get("location"), {
    headers: { cookie: [...jar].map(([name, value]) => `${name}=${value}`).join("; ") },
    redirect: "manual",
  });
  assert.equal(callback.status, 301);
  for (const line of setCookies(callback)) {
    const pair = line.split(";", 1)[0];
    const index = pair.indexOf("=");
    if (index > 0) jar.set(pair.slice(0, index), pair.slice(index + 1));
  }
  const finish = await runtime.dispatchFetch(callback.headers.get("location"), {
    headers: { cookie: [...jar].map(([name, value]) => `${name}=${value}`).join("; ") },
    redirect: "manual",
  });
  assert.equal(finish.status, 301);
  for (const line of setCookies(finish)) {
    const pair = line.split(";", 1)[0];
    const index = pair.indexOf("=");
    if (index > 0) jar.set(pair.slice(0, index), pair.slice(index + 1));
  }
  const sessionCookie = jar.get(`a_session_${project}`);
  assert.ok(sessionCookie, "OAuth sign-in set the project session cookie");
  return { location: finish.headers.get("location"), sessionCookie, cookie: `a_session_${project}=${sessionCookie}` };
}

try {
  const probe = await runtime.getD1Database("PLATFORM");
  await probe.prepare("SELECT 1 AS one").first();
  const file = sqliteFile(resolve(dataDirectory));
  assert.ok(file, "Miniflare created a D1 sqlite database");
  console.log("d1 sqlite", file);
  const local = new DatabaseSync(file);
  local.exec("PRAGMA foreign_keys=ON;");

  const migrations = resolve(here, "../../worker/migrations");
  for (const migration of readdirSync(migrations)
    .filter((name) => name.endsWith(".sql") && name <= "0100_")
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
  local.exec(
    "INSERT INTO platform_projects(id,rest_enabled,account_enabled,services,auth_policy,platform_hosts) VALUES " +
      `('${foreign}',1,1,'{"account":true}','{"duration":3600,"limit":0,"maxSessions":10}','["127.0.0.1"]');`,
  );
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  await db
    .prepare("UPDATE platform_projects SET platform_hosts=? WHERE id IN (?,?)")
    .bind(JSON.stringify(["127.0.0.1", "localhost", "app.example.test"]), project, foreign)
    .run();
  assert.ok(await db.prepare("SELECT id FROM platform_projects WHERE id=?").bind(project).first(), "project fixture imported");
  assert.ok(await db.prepare("SELECT id FROM platform_projects WHERE id=?").bind(foreign).first(), "foreign project written");

  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)")
    .bind(
      project,
      "proof-session-full",
      digest,
      JSON.stringify(["users.read", "users.write", "sessions.read", "sessions.write"]),
      "{}",
    )
    .run();

  console.log("checkpoint: migrations and projects");

  // ------------------------------------------------------------------ create/use
  await addUser(project, "flow-user", "flow@proof.test");
  const created = await request("POST", "/users/flow-user/sessions", {
    key,
    status: 201,
  });
  // Reference: Users/Http/Users/Sessions/Create.php returns `Store::encode()` of
  // `{id: userId, secret}`, the credential a client presents as the session.
  const createdCredential = created.body.secret;
  assert.ok(createdCredential, "server session creation reveals the credential");
  const createdDecoded = JSON.parse(Buffer.from(createdCredential, "base64").toString("utf8"));
  assert.deepEqual(Object.keys(createdDecoded), ["id", "secret"], "the credential is the encoded session store");
  assert.equal(createdDecoded.id, "flow-user", "the store carries the user ID");
  assert.match(createdDecoded.secret, /^[0-9a-f]{256}$/, "the store carries the raw session secret");
  assert.equal(created.body.provider, "server");
  assert.equal(created.body.userId, "flow-user");
  await request("GET", "/account", { headers: { "x-appwrite-session": createdCredential } });
  await request("GET", "/account", { cookie: cookie(project, createdCredential) });
  await request("GET", "/account", { cookie: cookie(project, createdCredential, true) });
  await request("GET", "/account", {
    headers: { "x-fallback-cookies": JSON.stringify({ [`a_session_${project}`]: createdCredential }) },
  });
  passed("create_use_cookie_legacy_header_fallback");

  // ------------------------------------------------------- cookie attributes
  const anonymous = await request("POST", "/account/sessions/anonymous", { status: 201 });
  const primary = cookieValue(anonymous.cookies, `a_session_${project}`);
  const legacy = cookieValue(anonymous.cookies, `a_session_${project}_legacy`);
  assert.ok(primary && legacy, "anonymous sign-in sets primary and legacy cookies");
  const primaryLine = anonymous.cookies.find((line) => line.startsWith(`a_session_${project}=`));
  const legacyLine = anonymous.cookies.find((line) => line.startsWith(`a_session_${project}_legacy=`));
  assert.match(primaryLine, /; Path=\//);
  assert.match(primaryLine, /; HttpOnly/);
  assert.match(primaryLine, /; SameSite=None/);
  assert.doesNotMatch(primaryLine, /; Secure/);
  assert.doesNotMatch(primaryLine, /; Domain=/);
  assert.match(legacyLine, /; Path=\//);
  assert.match(legacyLine, /; HttpOnly/);
  assert.doesNotMatch(legacyLine, /; SameSite/);
  assert.doesNotMatch(legacyLine, /; Secure/);
  assert.doesNotMatch(legacyLine, /; Domain=/);

  const customHost = await request("POST", "/account/sessions/anonymous", { status: 201, host: "app.example.test" });
  const customHostLine = customHost.cookies.find((line) => line.startsWith(`a_session_${project}=`));
  assert.match(customHostLine, /; Domain=\.app\.example\.test/);

  const anonymousAccount = (await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)) })).body;
  const anonymousUser = anonymousAccount.$id;
  // The users collection gives passwordPwned no default and the Account model
  // renders an unset optional rule as null (Utopia/Response.php output()).
  assert.equal(anonymousAccount.passwordPwned, null);
  assert.ok(Object.hasOwn(anonymousAccount, "passwordPwned"));
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(legacy), true) });
  assert.equal(
    (await request("GET", "/account", { headers: { "x-appwrite-session": decodeURIComponent(primary) } })).body.$id,
    anonymousUser,
  );
  await request("GET", "/account", {
    headers: { "x-fallback-cookies": JSON.stringify({ [`a_session_${project}`]: decodeURIComponent(primary) }) },
  });
  passed("cookie_attributes_and_every_credential_transport");

  // --------------------------------------------------------------- expiry
  const anonymousSession = await db
    .prepare("SELECT id, created_at_ms, expires_at_ms FROM platform_sessions WHERE project_id=? AND user_id=?")
    .bind(project, anonymousUser)
    .first();
  assert.ok(anonymousSession);
  await db
    .prepare("UPDATE platform_sessions SET expires_at_ms=? WHERE project_id=? AND user_id=? AND id=?")
    .bind(Date.now() - 1000, project, anonymousUser, anonymousSession.id)
    .run();
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)), status: 401 });
  await db
    .prepare("UPDATE platform_sessions SET expires_at_ms=? WHERE project_id=? AND user_id=? AND id=?")
    .bind(Date.now() + 86_400_000, project, anonymousUser, anonymousSession.id)
    .run();
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)) });
  passed("expired_session_refused_live_session_accepted");

  // ------------------------------------------- sessionsInvalidatedAt boundary
  await db
    .prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?")
    .bind(anonymousSession.created_at_ms, project)
    .run();
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)), status: 401 });
  await db
    .prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?")
    .bind(anonymousSession.created_at_ms - 1, project)
    .run();
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)) });
  await db.prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=NULL WHERE id=?").bind(project).run();
  passed("invalidation_boundary_is_created_at_strictly_after");

  // ------------------------------------------------------- logout and replay
  const logout = await request("DELETE", "/account/sessions/current", {
    cookie: cookie(project, decodeURIComponent(primary)),
    status: 204,
  });
  const clearedPrimary = logout.cookies.find((line) => line.startsWith(`a_session_${project}=`));
  const clearedLegacy = logout.cookies.find((line) => line.startsWith(`a_session_${project}_legacy=`));
  assert.match(clearedPrimary, new RegExp(`^a_session_${project}=deleted;`));
  assert.match(clearedPrimary, /; Max-Age=0/);
  assert.match(clearedPrimary, /; SameSite=None/);
  assert.match(clearedLegacy, new RegExp(`^a_session_${project}_legacy=deleted;`));
  assert.match(clearedLegacy, /; Max-Age=0/);
  await request("GET", "/account", { cookie: cookie(project, decodeURIComponent(primary)), status: 401 });
  await request("GET", "/account", { headers: { "x-appwrite-session": decodeURIComponent(primary) }, status: 401 });
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
        .bind(project, anonymousUser, anonymousSession.id)
        .first()
    ).total,
    0,
  );
  passed("logout_clears_cookies_and_replayed_credentials_are_refused");

  // --------------------------------------------------------- deleted user
  await addUser(project, "doomed-user", "doomed@proof.test");
  const doomed = await addSession(project, "doomed-user", { id: "doomed-session", secret: "doomed-secret" });
  const doomedSeconds = Math.floor(Date.now() / 1000);
  const doomedToken = signJwt({
    projectId: project,
    userId: "doomed-user",
    sessionId: doomed.sessionId,
    iat: doomedSeconds,
    exp: doomedSeconds + 3600,
  });
  await request("GET", "/account", { cookie: cookie(project, doomed.credential) });
  await request("GET", "/account", { jwt: doomedToken });
  await request("DELETE", "/account", { cookie: cookie(project, doomed.credential), status: 204 });
  await request("GET", "/account", { cookie: cookie(project, doomed.credential), status: 401 });
  await request("GET", "/account", { jwt: doomedToken, status: 401 });
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?")
        .bind(project, "doomed-user")
        .first()
    ).total,
    0,
  );
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_users WHERE project_id=? AND id=?")
        .bind(project, "doomed-user")
        .first()
    ).total,
    0,
  );
  passed("deleted_user_sessions_and_jwts_are_gone");

  // ------------------------------------------------------------------- JWT
  await addUser(project, "jwt-user", "jwt@proof.test");
  await addUser(foreign, "jwt-user", "jwt@proof.test");
  const unique = await addSession(project, "jwt-user", { id: "jwt-unique", secret: "jwt-unique-secret" });
  const nowSeconds = Math.floor(Date.now() / 1000);
  const uniqueJwt = signJwt({
    projectId: project,
    userId: "jwt-user",
    sessionId: unique.sessionId,
    iat: nowSeconds,
    exp: nowSeconds + 3600,
  });
  await request("GET", "/account", { jwt: uniqueJwt });
  await request("GET", "/account", { projectId: foreign, jwt: uniqueJwt, status: 401 });

  const legacyJwt = signJwt({ userId: "jwt-user", sessionId: unique.sessionId, iat: nowSeconds, exp: nowSeconds + 3600 });
  await request("GET", "/account", { jwt: legacyJwt });

  const sessionless = signJwt({ projectId: project, userId: "jwt-user", iat: nowSeconds, exp: nowSeconds + 3600 });
  await request("GET", "/account", { jwt: sessionless });
  await request("GET", "/account", { projectId: foreign, jwt: sessionless, status: 401 });

  await addSession(project, "jwt-user", { id: "jwt-shared", secret: "jwt-shared-a" });
  await addSession(foreign, "jwt-user", { id: "jwt-shared", secret: "jwt-shared-b" });
  const owner = await db.prepare("SELECT project_id, ambiguous FROM platform_jwt_session_owners WHERE session_id=?").bind("jwt-shared").first();
  assert.equal(owner.ambiguous, 1);
  const ambiguousBound = signJwt({
    projectId: project,
    userId: "jwt-user",
    sessionId: "jwt-shared",
    iat: nowSeconds,
    exp: nowSeconds + 3600,
  });
  await request("GET", "/account", { jwt: ambiguousBound, status: 401 });
  const ambiguousLegacy = signJwt({ userId: "jwt-user", sessionId: "jwt-shared", iat: nowSeconds, exp: nowSeconds + 3600 });
  await request("GET", "/account", { jwt: ambiguousLegacy, status: 401 });

  // The ownership tombstone outlives the row that made the ID ambiguous: deleting
  // the foreign copy does not make the remaining session usable again.
  await db
    .prepare("DELETE FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(foreign, "jwt-user", "jwt-shared")
    .run();
  await request("GET", "/account", { jwt: ambiguousBound, status: 401 });
  await request("GET", "/account", { jwt: ambiguousLegacy, status: 401 });

  // An owner row that names another project is refused even when the token
  // carries this project; the session is not accepted from a foreign project.
  await addSession(project, "jwt-user", { id: "jwt-owner-mismatch", secret: "jwt-owner-mismatch" });
  await db
    .prepare("UPDATE platform_jwt_session_owners SET project_id=? WHERE session_id=?")
    .bind(foreign, "jwt-owner-mismatch")
    .run();
  const mismatched = signJwt({
    projectId: project,
    userId: "jwt-user",
    sessionId: "jwt-owner-mismatch",
    iat: nowSeconds,
    exp: nowSeconds + 3600,
  });
  await request("GET", "/account", { jwt: mismatched, status: 401 });
  passed("jwt_binds_project_session_owner_and_ambiguity");

  // ------------------------------------------------------- renewal rotation
  const renew = await addSession(project, "jwt-user", { id: "renew-session", secret: "renew-secret" });
  const beforeRenew = await db
    .prepare("SELECT expires_at_ms FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "jwt-user", renew.sessionId)
    .first();
  await request("PATCH", `/account/sessions/${renew.sessionId}`, { cookie: cookie(project, renew.credential) });
  const afterRenew = await db
    .prepare("SELECT expires_at_ms FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, "jwt-user", renew.sessionId)
    .first();
  assert.ok(afterRenew.expires_at_ms > beforeRenew.expires_at_ms, "renewal extends the stored expiry");
  await request("GET", "/account", { cookie: cookie(project, renew.credential) });

  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(project, "jwt-user", renew.sessionId, "lease-one", Date.now() + 30_000)
    .run();
  const blocked = await db
    .prepare(
      "INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?1,?2,?3,?4,?5) " +
        "ON CONFLICT(project_id,user_id,session_id) DO UPDATE SET nonce=excluded.nonce,expires_at_ms=excluded.expires_at_ms " +
        "WHERE platform_session_refresh.expires_at_ms<=(CAST(unixepoch('subsec') * 1000 AS INTEGER)) RETURNING nonce",
    )
    .bind(project, "jwt-user", renew.sessionId, "lease-two", Date.now() + 30_000)
    .run();
  assert.equal(blocked.results.length, 0, "an active rotation lease refuses a replay");
  const wrongRelease = await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=? AND nonce=?")
    .bind(project, "jwt-user", renew.sessionId, "not-the-nonce")
    .run();
  assert.equal(wrongRelease.meta.changes, 0, "a stale nonce cannot release the lease");
  const rightRelease = await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=? AND nonce=?")
    .bind(project, "jwt-user", renew.sessionId, "lease-one")
    .run();
  assert.equal(rightRelease.meta.changes, 1, "the matching nonce releases the lease");
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(project, "jwt-user", renew.sessionId, "lease-expired", Date.now() - 1)
    .run();
  const reclaimed = await db
    .prepare(
      "INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?1,?2,?3,?4,?5) " +
        "ON CONFLICT(project_id,user_id,session_id) DO UPDATE SET nonce=excluded.nonce,expires_at_ms=excluded.expires_at_ms " +
        "WHERE platform_session_refresh.expires_at_ms<=(CAST(unixepoch('subsec') * 1000 AS INTEGER)) RETURNING nonce",
    )
    .bind(project, "jwt-user", renew.sessionId, "lease-new", Date.now() + 30_000)
    .run();
  assert.equal(reclaimed.results.length, 1, "an expired lease can be reclaimed");
  await db.prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?").bind(project, "jwt-user", renew.sessionId).run();
  passed("session_renewal_and_rotation_lease_replay");

  // --------------------------------------------- OAuth provider-token rotation
  const linked = await oauth("mock");
  assert.ok(linked.location.startsWith(success), `OAuth sign-in returned to success: ${linked.location}`);
  const oauthSessions = await request("GET", "/account/sessions", { cookie: linked.cookie });
  const current = oauthSessions.body.sessions.find((entry) => entry.current);
  assert.ok(current, "OAuth session is current");
  const oauthUser = current.userId;
  const beforeRotation = await db
    .prepare("SELECT provider_credentials, response FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, oauthUser, current.$id)
    .first();
  assert.ok(beforeRotation.provider_credentials, "OAuth session stores sealed provider credentials");
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(project, oauthUser, current.$id, "oauth-active-lease", Date.now() + 30_000)
    .run();
  const conflict = await request("PATCH", `/account/sessions/${current.$id}`, {
    cookie: linked.cookie,
    status: 409,
  });
  assert.equal(conflict.body.type, "general_conflict");
  await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?")
    .bind(project, oauthUser, current.$id)
    .run();
  await request("PATCH", `/account/sessions/${current.$id}`, { cookie: linked.cookie });
  const afterRotation = await db
    .prepare("SELECT provider_credentials, response FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(project, oauthUser, current.$id)
    .first();
  assert.notEqual(afterRotation.provider_credentials, beforeRotation.provider_credentials, "provider credentials rotate");
  const rotated = JSON.parse(afterRotation.response);
  assert.equal(rotated.providerAccessToken ?? "", "");
  assert.equal(rotated.providerRefreshToken ?? "", "");
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?")
        .bind(project, oauthUser, current.$id)
        .first()
    ).total,
    0,
    "the rotation lease is released after the update",
  );
  passed("oauth_provider_token_rotation_releases_lease");

  // ------------------------------------------------------ cross-project denial
  await addUser(foreign, "foreign-user", "foreign@proof.test");
  // The same user ID exists in both projects with different secrets: project A's
  // credential must not resolve project B's row just because the user matches.
  await addUser(foreign, "flow-user", "flow-foreign@proof.test");
  await addSession(foreign, "flow-user", { id: "flow-foreign-session", secret: "flow-foreign-secret" });
  const foreignSession = await addSession(foreign, "foreign-user", { id: "foreign-session", secret: "foreign-secret" });
  await request("GET", "/account", { projectId: foreign, cookie: cookie(foreign, foreignSession.credential) });
  await request("GET", "/account", { projectId: foreign, headers: { "x-appwrite-session": createdCredential }, status: 401 });
  await request("GET", "/account", { projectId: foreign, jwt: uniqueJwt, status: 401 });
  // The cookie name is project-specific, so project A's cookie is not even read
  // for project B; both the legacy and primary forms stay guests.
  await request("GET", "/account", {
    projectId: foreign,
    cookie: `a_session_${project}=${encodeURIComponent(createdCredential)}; a_session_${project}_legacy=${encodeURIComponent(createdCredential)}`,
    status: 401,
  });
  passed("cross_project_credentials_and_jwts_are_refused");

  // ------------------------------------------------------- bulk invalidation
  await addUser(project, "bulk-user", "bulk@proof.test");
  const bulk = await request("POST", "/users/bulk-user/sessions", { key, status: 201 });
  const bulkCredential = bulk.body.secret;
  await request("GET", "/account", { cookie: cookie(project, bulkCredential) });
  const revoke = await request("DELETE", "/project/sessions", { key, status: 204 });
  assert.equal(revoke.body, null);
  await request("GET", "/account", { cookie: cookie(project, bulkCredential), status: 401 });
  const invalidated = await db
    .prepare("SELECT sessions_invalidated_at_ms FROM platform_projects WHERE id=?")
    .bind(project)
    .first();
  assert.ok(invalidated.sessions_invalidated_at_ms > 0, "bulk invalidation records the project timestamp");
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id=? AND user_id=?")
        .bind(project, "bulk-user")
        .first()
    ).total,
    1,
    "the revocation happens at resolution, not only by deleting rows",
  );
  // The invalidation timestamp has millisecond precision and a session created in
  // the same millisecond is refused by the reference (`createdAt <= invalidated`).
  await new Promise((resolve) => setTimeout(resolve, 10));
  const afterBulk = await request("POST", "/users/bulk-user/sessions", { key, status: 201 });
  const afterBulkCredential = afterBulk.body.secret;
  await request("GET", "/account", { cookie: cookie(project, afterBulkCredential) });
  passed("bulk_invalidation_refuses_old_sessions_and_accepts_new_ones");

  console.log(JSON.stringify({ project, foreign, scenarios: results }, null, 2));
} catch (error) {
  console.error("session-lifecycle-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}