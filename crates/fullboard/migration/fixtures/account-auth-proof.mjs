// Account authentication proof: LDAP, phone and OAuth2 session/token routes.
//
// Usage:
//   node crates/fullboard/migration/fixtures/account-auth-proof.mjs \
//     crates/fullboard/worker/build /tmp/account-auth-proof-data \
//     /tmp/opencode/migration-target/debug/fullboard-migration
//
// The proof imports two projects through the real `projects-sql` importer, then
// drives the Worker bundle with Miniflare. It covers the eight Account routes
// that the registry reports as `discovered`:
//
//   POST /v1/account/sessions/ldap
//   POST /v1/account/tokens/phone
//   POST /v1/account/sessions/phone
//   POST /v1/account/verifications/phone
//   POST /v1/account/verification/phone
//   PUT  /v1/account/verifications/phone
//   PUT  /v1/account/verification/phone
//   PUT  /v1/account/sessions/phone
//
// and the five OAuth2 session/token routes reported as partial:
//
//   GET  /v1/account/sessions/oauth2/:provider
//   GET  /v1/account/sessions/oauth2/:provider/redirect
//   GET  /v1/account/sessions/oauth2/callback/:provider/:projectId
//   POST /v1/account/sessions/oauth2/callback/:provider/:projectId
//   GET  /v1/account/tokens/oauth2/:provider
//
// The OAuth2 section exercises the mock provider, a custom auth0 domain served
// by an outbound stub (token and userinfo at the configured address), provider
// error relays, browser binding, token single-use/revocation and project
// isolation, and the reference `URL::unparse` shape of the success and failure
// redirects (query order and the trailing `#`). It also covers
// `POST /v1/account/sessions/id-token` reading its JSON body after the
// impersonation probe, the impersonated `GET /v1/account/identities` list
// (target rows, provider tokens blanked) and the reference reason for a
// `search` on `GET /v1/users/identities`. A second Miniflare instance without
// `_APP_SMS_PROVIDER` proves the documented 503 `general_phone_disabled` refusal.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, generateKeyPairSync } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node account-auth-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "account-auth-proof";
const other = "account-auth-proof-b";
const opensslKey = "account-auth-proof-openssl-key";
const success = "http://localhost/v1/mock/tests/general/oauth2/success";
const failure = "http://localhost/v1/mock/tests/general/oauth2/failure";
const customDomain = "custom.example.test";
const results = [];
const customRequests = [];
// The mock native OIDC provider is offered only with a signing key, as in the
// A/B candidate (`run-ab-parity.sh` generates one per run).
const mockOidcJwk = JSON.stringify(generateKeyPairSync("rsa", { modulusLength: 2048 }).privateKey.export({ format: "jwk" }));

const passed = (scenario) => {
  results.push({ id: "account-auth-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};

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

const configuration = (bindings) => ({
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
  queueProducers: { EVENTS: "account-auth-proof-events" },
  queueConsumers: { "account-auth-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  bindings,
  outboundService: async (request) => {
    const url = new URL(request.url);
    customRequests.push({ url: url.toString(), method: request.method, headers: [...request.headers] });
    if (url.hostname !== customDomain) {
      return new Response("unexpected outbound host", { status: 502 });
    }
    if (url.pathname === "/oauth/token" && request.method === "POST") {
      const body = await request.text();
      const fields = new URLSearchParams(body);
      if (
        fields.get("grant_type") !== "authorization_code" ||
        fields.get("code") !== "custom-code" ||
        fields.get("client_id") !== "custom-client" ||
        fields.get("client_secret") !== "custom-secret"
      ) {
        return Response.json({ error: "invalid_grant" }, { status: 400 });
      }
      return Response.json({
        access_token: "custom-access",
        refresh_token: "custom-refresh",
        expires_in: 3600,
        token_type: "Bearer",
      });
    }
    if (url.pathname === "/userinfo" && request.method === "GET") {
      const authorization = request.headers.get("authorization") || "";
      if (!authorization.startsWith("Bearer ")) {
        return new Response("unauthorized", { status: 401 });
      }
      return Response.json({
        sub: "custom-user",
        name: "Custom User",
        email: "custom@example.test",
        email_verified: true,
        picture: "https://cdn.example.test/avatar.png",
      });
    }
    return new Response("not found", { status: 404 });
  },
});

let runtime = new Miniflare(
  convertV4MiniflareOptions({
    ...configuration({
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_SMS_PROVIDER: "mock",
      _APP_MOCK_OIDC_PRIVATE_JWK: mockOidcJwk,
      _APP_PWNED_PASSWORDS_DSN: "mock://localhost",
      AUTH_EMAIL_FROM: "proof@localhost.test",
      _APP_CONSOLE_URL: "http://localhost",
    }),
  }),
);

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const stamp = "2026-01-01T00:00:00.000Z";

let db;

function profile(
  id,
  { name = id, email = "", phone = "", phoneVerification = false, targets = [], impersonator = false } = {},
) {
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
    phone,
    emailVerification: Boolean(email),
    phoneVerification,
    mfa: false,
    prefs: {},
    targets,
    accessedAt: stamp,
    impersonator,
    impersonatorUserId: null,
  };
}

async function addUser(projectId, id, options = {}) {
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile," +
        "membership_roles,email) VALUES(?,?,1,0,1,'{}',?, '[]',?)",
    )
    .bind(projectId, id, JSON.stringify(profile(id, options)), options.email || null)
    .run();
  return profile(id, options);
}

async function addSession(projectId, user, secret) {
  const id = `${user}-session-${sha256(secret).slice(0, 10)}`;
  const created = Date.now() - 1_000;
  await db
    .prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response," +
        "native_session,device_id,mfa_checked_at_ms) VALUES(?,?,?,?,?,?,1,?,1,NULL,NULL)",
    )
    .bind(
      projectId,
      user,
      id,
      sha256(secret),
      created,
      created + 86_400_000,
      JSON.stringify({
        $id: id,
        $createdAt: new Date(created).toISOString(),
        $updatedAt: new Date(created).toISOString(),
        provider: "email",
        factors: ["password"],
        ip: "127.0.0.1",
        countryCode: "--",
        expire: new Date(created + 86_400_000).toISOString(),
      }),
    )
    .run();
  return { id, cookie: cookieFor(projectId, user, secret, id) };
}

function cookieFor(projectId, user, secret, sessionId = "") {
  const encoded = Buffer.from(JSON.stringify({ id: user, secret, sessionId })).toString("base64");
  return `a_session_${projectId}=${encodeURIComponent(encoded)}`;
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

function cookieHeader(jar) {
  return Object.entries(jar)
    .map(([name, value]) => `${name}=${value}`)
    .join("; ");
}

async function request(
  projectId,
  method,
  path,
  { cookie, key, jwt, json, headers: extraHeaders, status = 200, body, contentType, redirect = "manual" } = {},
) {
  const headers = { "x-appwrite-project": projectId, ...extraHeaders };
  if (cookie) headers.cookie = cookie;
  if (key) headers["x-appwrite-key"] = key;
  if (jwt) headers["x-appwrite-jwt"] = jwt;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  } else if (contentType) {
    headers["content-type"] = contentType;
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, {
    method,
    headers,
    body,
    redirect,
  });
  const text = await response.text();
  let data = text;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (status !== null && response.status !== status) {
    throw new Error(
      `${method} ${projectId} ${path}: expected ${status}, got ${response.status}: ${text}`,
    );
  }
  return { status: response.status, headers: response.headers, body: data, text, location: response.headers.get("location") };
}

async function follow(target, jar) {
  const cookie = jar && Object.keys(jar).length ? cookieHeader(jar) : null;
  const response = await runtime.dispatchFetch(target, {
    headers: cookie ? { cookie } : {},
    redirect: "manual",
  });
  if (jar) Object.assign(jar, cookiesOf(response));
  return {
    status: response.status,
    headers: response.headers,
    location: response.headers.get("location"),
    body: await response.text(),
  };
}

function oauthStart(kind, provider, projectId, { jar, state = "proof", successUrl, failureUrl } = {}) {
  const query = new URLSearchParams({
    success: successUrl || success,
    failure: failureUrl || failure,
    state,
  });
  const path = `/account/${kind === "token" ? "tokens" : "sessions"}/oauth2/${provider}?${query}`;
  const headers = { "x-appwrite-project": projectId, ...(jar && Object.keys(jar).length ? { cookie: cookieHeader(jar) } : {}) };
  return runtime
    .dispatchFetch("http://127.0.0.1/v1" + path, { headers, redirect: "manual" })
    .then(async (response) => {
      if (jar) Object.assign(jar, cookiesOf(response));
      return { status: response.status, location: response.headers.get("location"), text: await response.text() };
    });
}

async function oauthComplete(startLocation, jar) {
  const authorize = await follow(startLocation, jar);
  assert.equal(authorize.status, 301, "provider authorization redirect");
  const callback = await follow(authorize.location, jar);
  assert.equal(callback.status, 301, "callback relay");
  const complete = await follow(callback.location, jar);
  assert.equal(complete.status, 301, "redirect completion");
  return { ...complete, authorize, callback };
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
    input: readFileSync(resolve(here, "account-auth-projects.jsonl")),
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
  for (const id of [project, other]) {
    const row = await db.prepare("SELECT id FROM platform_projects WHERE id=?").bind(id).first();
    assert.ok(row, `project ${id} was imported`);
    await db
      .prepare("UPDATE platform_projects SET platform_hosts=? WHERE id=?")
      .bind(JSON.stringify(["localhost", "127.0.0.1"]), id)
      .run();
  }

  const phoneUser = await addUser(project, "phone-user", { phone: "+12025550111" });
  assert.equal(phoneUser.phone, "+12025550111");
  const phoneSession = await addSession(project, "phone-user", "phone-session-secret");
  await addUser(project, "phone-verified", { phone: "+12025550112", phoneVerification: true });
  await addUser(other, "phone-user", { phone: "+12025550111" });
  await addUser(other, "other-user", { phone: "+12025550112", phoneVerification: true });

  // --- LDAP session --------------------------------------------------------
  const ldapInput = { username: "directory-user", password: "Directory#123" };
  const ldapUnconfigured = await request(project, "POST", "/account/sessions/ldap", {
    json: ldapInput,
    status: 501,
  });
  assert.equal(ldapUnconfigured.body.type, "user_auth_method_unsupported");
  const ldapShort = await request(project, "POST", "/account/sessions/ldap", {
    json: { username: "directory-user", password: "" },
    status: 400,
  });
  assert.equal(ldapShort.body.type, "general_argument_invalid");
  assert.match(ldapShort.body.message, /password/);
  const ldapDuration = await request(project, "POST", "/account/sessions/ldap", {
    json: { ...ldapInput, duration: 10 },
    status: 400,
  });
  assert.equal(ldapDuration.body.type, "general_argument_invalid");
  await db
    .prepare("UPDATE platform_projects SET project_metadata=json_set(project_metadata,'$.ldap',json(?)) WHERE id=?")
    .bind(JSON.stringify({ hosts: ["ldap.example.test"], baseDn: "dc=example,dc=test" }), project)
    .run();
  const ldapConfigured = await request(project, "POST", "/account/sessions/ldap", {
    json: ldapInput,
    status: 501,
  });
  assert.equal(ldapConfigured.body.type, "general_service_unsupported");
  assert.doesNotMatch(ldapConfigured.body.message, /ldap\.example\.test|dc=example/);
  const ldapIsolated = await request(other, "POST", "/account/sessions/ldap", {
    json: ldapInput,
    status: 501,
  });
  assert.equal(ldapIsolated.body.type, "user_auth_method_unsupported");
  await db.prepare("UPDATE platform_projects SET auth_policy=json_set(auth_policy,'$.duration',3600) WHERE id=?").bind(other).run();
  const ldapTooLong = await request(other, "POST", "/account/sessions/ldap", {
    json: { ...ldapInput, duration: 7200 },
    status: 400,
  });
  assert.equal(ldapTooLong.body.type, "general_argument_invalid");
  assert.match(ldapTooLong.body.message, /project maximum/);
  passed("ldap_configured_and_unconfigured_refusals_with_isolation");

  // --- Phone token and session --------------------------------------------
  const guestToken = await request(project, "POST", "/account/tokens/phone", {
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  assert.ok(guestToken.body.secret, "a guest receives the encoded proof");
  const guestSession = await request(project, "PUT", "/account/sessions/phone", {
    json: { userId: "phone-verified", secret: guestToken.body.secret },
    status: 201,
  });
  assert.equal(guestSession.body.provider, "phone");
  assert.deepEqual(guestSession.body.factors, ["phone"]);
  const guestReplay = await request(project, "PUT", "/account/sessions/phone", {
    json: { userId: "phone-verified", secret: guestToken.body.secret },
    status: 401,
  });
  assert.equal(guestReplay.body.type, "user_invalid_token");
  const aliasToken = await request(project, "POST", "/account/sessions/phone", {
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  assert.ok(aliasToken.body.secret, "the legacy session alias returns the same token");
  const aliasSession = await request(project, "PUT", "/account/sessions/phone", {
    json: { userId: "phone-verified", secret: aliasToken.body.secret },
    status: 201,
  });
  assert.equal(aliasSession.body.userId, "phone-verified");

  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?, '{}')")
    .bind(project, "phone-basic", sha256("phone-basic-key"), JSON.stringify(["sessions.write"]))
    .run();
  const hidden = await request(project, "POST", "/account/tokens/phone", {
    key: "phone-basic-key",
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  assert.equal(hidden.body.secret, "", "a sessions.write key that cannot mint users never sees the proof");

  const invalidPhone = await request(project, "POST", "/account/tokens/phone", {
    json: { userId: "unique()", phone: "+1" },
    status: 400,
  });
  assert.equal(invalidPhone.body.type, "general_argument_invalid");
  const invalidUser = await request(project, "POST", "/account/tokens/phone", {
    json: { userId: "bad id!", phone: "+12025550112" },
    status: 400,
  });
  assert.equal(invalidUser.body.type, "general_argument_invalid");
  const crossProjectToken = await request(project, "POST", "/account/tokens/phone", {
    json: { userId: "unique()", phone: "+12025550112" },
    status: 201,
  });
  const crossProject = await request(other, "PUT", "/account/sessions/phone", {
    json: { userId: "phone-verified", secret: crossProjectToken.body.secret },
    status: 401,
  });
  assert.equal(crossProject.body.type, "user_invalid_token");
  passed("phone_tokens_create_sessions_replay_refused_and_projects_are_isolated");

  // --- Phone verification --------------------------------------------------
  const verify = await request(project, "POST", "/account/verifications/phone", {
    cookie: phoneSession.cookie,
    status: 201,
  });
  assert.equal(verify.body.secret, "246810");
  const verifyAlias = await request(project, "POST", "/account/verification/phone", {
    cookie: phoneSession.cookie,
    status: 201,
  });
  assert.equal(verifyAlias.body.secret, "246810");
  const confirmed = await request(project, "PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: verify.body.secret },
    status: 200,
  });
  assert.equal(confirmed.body.userId, "phone-user");
  const confirmedAlias = await request(project, "PUT", "/account/verification/phone", {
    json: { userId: "phone-user", secret: verifyAlias.body.secret },
    status: 200,
  });
  assert.equal(confirmedAlias.body.userId, "phone-user");
  const verifiedAccount = await request(project, "GET", "/account", { cookie: phoneSession.cookie });
  assert.equal(verifiedAccount.body.phoneVerification, true);
  const replay = await request(project, "PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: verify.body.secret },
    status: 401,
  });
  assert.equal(replay.body.type, "user_invalid_token");
  const wrong = await request(project, "PUT", "/account/verification/phone", {
    json: { userId: "phone-user", secret: "000000" },
    status: 401,
  });
  assert.equal(wrong.body.type, "user_invalid_token");
  const unknown = await request(project, "PUT", "/account/verifications/phone", {
    json: { userId: "missing-user", secret: "000000" },
    status: 404,
  });
  assert.equal(unknown.body.type, "user_not_found");
  const badUser = await request(project, "PUT", "/account/verifications/phone", {
    json: { userId: "bad id!", secret: "000000" },
    status: 400,
  });
  assert.equal(badUser.body.type, "general_argument_invalid");
  const emptySecret = await request(project, "PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: "" },
    status: 400,
  });
  assert.equal(emptySecret.body.type, "general_argument_invalid");
  const alreadyVerified = await request(project, "POST", "/account/verifications/phone", {
    cookie: phoneSession.cookie,
    status: 409,
  });
  assert.equal(alreadyVerified.body.type, "user_phone_already_verified");
  const noPhone = await addUser(project, "no-phone", {});
  assert.equal(noPhone.phone, "");
  const noPhoneSession = await addSession(project, "no-phone", "no-phone-secret");
  const noPhoneVerify = await request(project, "POST", "/account/verifications/phone", {
    cookie: noPhoneSession.cookie,
    status: 400,
  });
  assert.equal(noPhoneVerify.body.type, "user_phone_not_found");
  await request(project, "POST", "/account/verifications/phone", { status: 401 });
  const otherProjectConfirm = await request(other, "PUT", "/account/verifications/phone", {
    json: { userId: "phone-user", secret: "246810" },
    status: 401,
  });
  assert.equal(otherProjectConfirm.body.type, "user_invalid_token");
  passed("phone_verification_success_aliases_errors_and_isolation");

  // --- OAuth2 mock session and token --------------------------------------
  const mockJar = {};
  const mockStart = await oauthStart("session", "mock", project, { jar: mockJar });
  assert.equal(mockStart.status, 301);
  const mockLocation = new URL(mockStart.location);
  assert.equal(mockLocation.host, "localhost");
  assert.equal(mockLocation.pathname, "/v1/mock/tests/general/oauth2");
  assert.equal(mockLocation.searchParams.get("state")?.length > 0, true);
  assert.ok(mockJar[`a_oauth2_${project}`], "start sets the browser binding cookie");
  const mockComplete = await oauthComplete(mockStart.location, mockJar);
  // The reference builds every success and failure redirect with
  // `URL::unparse(URL::parse(...))` (src/Appwrite/URL/URL.php:79), and
  // `URL::parse` defaults the fragment to '', so the Location ends in `#`.
  assert.equal(mockComplete.location, `${success}?state=proof#`);
  const mockCookie = mockComplete.headers
    .getSetCookie()
    .map((line) => line.split(";", 1)[0])
    .find((pair) => pair.startsWith(`a_session_${project}=`));
  assert.ok(mockCookie, "session flow returns a session cookie");
  const mockAccount = await request(project, "GET", "/account", { cookie: mockCookie });
  assert.ok(mockAccount.body.$id, "the provider profile created an account");

  const tokenJar = {};
  const tokenStart = await oauthStart("token", "mock", project, { jar: tokenJar });
  assert.equal(tokenStart.status, 301);
  const tokenComplete = await oauthComplete(tokenStart.location, {});
  // Reference order: the application query, then `secret`, `userId`, `state`.
  assert.match(tokenComplete.location, /^[^?#]+\?secret=[^&#]+&userId=[^&#]+&state=proof#$/);
  const tokenSuccess = new URL(tokenComplete.location);
  assert.equal(tokenSuccess.origin + tokenSuccess.pathname, success);
  assert.equal(tokenSuccess.searchParams.get("state"), "proof");
  const tokenSecret = tokenSuccess.searchParams.get("secret");
  const tokenUser = tokenSuccess.searchParams.get("userId");
  assert.ok(tokenSecret && tokenUser, "token flow returns a revocable login token");
  const tokenSession = await request(project, "POST", "/account/sessions/token", {
    json: { userId: tokenUser, secret: tokenSecret },
    status: 201,
  });
  assert.ok(tokenSession.body.$id);
  const tokenReplay = await request(project, "POST", "/account/sessions/token", {
    json: { userId: tokenUser, secret: tokenSecret },
    status: 401,
  });
  assert.equal(tokenReplay.body.type, "user_invalid_token");
  passed("oauth2_mock_session_and_token_flows_revoke_the_login_token");

  // --- Native ID-token sign-in reads its own JSON body ---------------------
  // The impersonation-selector probe must not consume the body the route then
  // parses; a consumed body answered 400 "The request body could not be read".
  const nativeMalformed = await request(project, "POST", "/account/sessions/id-token", {
    json: { provider: "mock", idToken: "not-a-compact-token" },
    status: 401,
  });
  assert.equal(nativeMalformed.body.type, "user_oauth2_token_invalid");
  assert.equal(nativeMalformed.body.message, "Malformed token");
  const nativeDisabled = await request(other, "POST", "/account/sessions/id-token", {
    json: { provider: "mock", idToken: "not-a-compact-token" },
    status: 412,
  });
  assert.equal(nativeDisabled.body.type, "project_provider_disabled");
  const issuedAt = Math.floor(Date.now() / 1000);
  const nativeClaims = {
    iss: "https://localhost/v1/mock",
    sub: "account-auth-native",
    aud: "aud-account-auth",
    email: "native-account@example.test",
    email_verified: true,
    iat: issuedAt,
    exp: issuedAt + 3600,
  };
  const minted = await request(
    project,
    "GET",
    `/mock/tests/general/oauth2/id-token?claims=${encodeURIComponent(JSON.stringify(nativeClaims))}`,
  );
  assert.equal(typeof minted.body.token, "string");
  const nativeSession = await request(project, "POST", "/account/sessions/id-token", {
    json: {
      provider: "mock",
      idToken: minted.body.token,
      name: "Native Account",
      accessToken: "native-provider-access",
      accessTokenExpiry: 300,
    },
    status: 201,
  });
  assert.equal(nativeSession.body.provider, "mock");
  assert.equal(nativeSession.body.providerUid, "account-auth-native");
  assert.equal(nativeSession.body.providerAccessToken, "native-provider-access");
  assert.equal(nativeSession.body.current, true);
  assert.deepEqual(nativeSession.body.factors, ["email", "oauth2"]);
  passed("native_id_token_sign_in_reads_the_json_body");

  // --- Impersonated identity reads ----------------------------------------
  // `access::require` substitutes the target for an impersonating actor; the
  // target's identities are listed with the provider tokens blanked, like the
  // reference model filter for an impersonated request.
  const nativeUser = nativeSession.body.userId;
  const nativeCookie = `a_session_${project}=${nativeSession.body.secret || JSON.parse(nativeSession.headers.get("x-fallback-cookies"))[`a_session_${project}`]}`;
  const ownIdentities = await request(project, "GET", "/account/identities", { cookie: nativeCookie });
  assert.equal(ownIdentities.body.total, 1);
  assert.equal(ownIdentities.body.identities[0].userId, nativeUser);
  assert.equal(ownIdentities.body.identities[0].providerAccessToken, "native-provider-access");
  await addUser(project, "identity-inspector", { email: "inspector@example.test", impersonator: true });
  const inspector = await addSession(project, "identity-inspector", "identity-inspector-secret");
  await addUser(project, "identity-plain", { email: "plain@example.test" });
  const plain = await addSession(project, "identity-plain", "identity-plain-secret");
  for (const headers of [
    { "x-appwrite-impersonate-user-id": nativeUser },
    { "x-appwrite-impersonate-user-email": "NATIVE-ACCOUNT@EXAMPLE.TEST" },
  ]) {
    const seen = await request(project, "GET", "/account/identities", { cookie: inspector.cookie, headers });
    assert.equal(seen.body.total, ownIdentities.body.total, JSON.stringify(headers));
    assert.deepEqual(
      seen.body.identities.map((identity) => identity.$id),
      ownIdentities.body.identities.map((identity) => identity.$id),
    );
    for (const identity of seen.body.identities) {
      assert.equal(identity.userId, nativeUser);
      assert.equal(identity.providerAccessToken, "");
      assert.equal(identity.providerRefreshToken, "");
      assert.equal(identity.providerIdToken, "");
    }
  }
  const unlinkAsTarget = await request(project, "DELETE", `/account/identities/${ownIdentities.body.identities[0].$id}`, {
    cookie: inspector.cookie,
    headers: { "x-appwrite-impersonate-user-id": nativeUser },
    status: 403,
  });
  assert.equal(unlinkAsTarget.body.type, "user_impersonation_read_only");
  const ignoredSelector = await request(project, "GET", "/account/identities", {
    cookie: plain.cookie,
    headers: { "x-appwrite-impersonate-user-id": nativeUser },
  });
  assert.equal(ignoredSelector.body.total, 0, "a user without the impersonator flag keeps its own identities");
  passed("impersonated_identity_list_shows_the_target_without_provider_tokens");

  // --- Identity list query reasons ----------------------------------------
  // `Users/Identities/XList.php` appends `Query::search('search', ...)`; the
  // identities collection has no `search` attribute, so `Database::find`
  // rejects it with the Utopia `Documents` validator description.
  const usersRead = "standard_account_auth_proof_users_read";
  const searchRejected = await request(project, "GET", "/users/identities?search=identity", {
    key: usersRead,
    status: 400,
  });
  assert.equal(searchRejected.body.type, "general_query_invalid");
  assert.equal(searchRejected.body.message, "Invalid query: Attribute not found in schema: search");
  const emptySearch = await request(project, "GET", "/users/identities?search=", { key: usersRead });
  assert.ok(emptySearch.body.total >= 1, "an empty search term is not a query");
  passed("identity_list_search_reports_the_reference_reason");

  // --- OAuth2 callback and complete errors -------------------------------
  const badProvider = await request(project, "GET", "/account/sessions/oauth2/not-a-provider", {
    status: 400,
  });
  assert.equal(badProvider.body.type, "general_argument_invalid");
  const disabledProvider = await request(project, "GET", "/account/sessions/oauth2/github", {
    status: 412,
  });
  assert.equal(disabledProvider.body.type, "project_provider_disabled");
  const emptyQuery = await request(project, "GET", "/account/sessions/oauth2/mock", {
    status: 301,
  });
  assert.ok(emptyQuery.location, "the default console success and failure URLs are derived");
  const badSuccess = await request(
    project,
    "GET",
    `/account/sessions/oauth2/mock?success=${encodeURIComponent("http://evil.example/success")}`,
    { status: 400 },
  );
  assert.equal(badSuccess.body.type, "general_argument_invalid");
  const longState = await request(
    project,
    "GET",
    `/account/sessions/oauth2/mock?state=${"x".repeat(257)}`,
    { status: 400 },
  );
  assert.equal(longState.body.type, "general_argument_invalid");

  const callback = await request(
    project,
    "GET",
    "/account/sessions/oauth2/callback/not-a-provider/account-auth-proof?code=synthetic&state=fixture",
    { status: 400 },
  );
  assert.equal(callback.body.type, "general_argument_invalid");
  const callbackRelay = await request(
    project,
    "GET",
    "/account/sessions/oauth2/callback/mock/account-auth-proof?code=synthetic-code&state=fixture%2Bstate&project=unrelated&projectId=ignored",
    { status: 301 },
  );
  const relayed = new URL(callbackRelay.location);
  assert.equal(relayed.pathname, "/v1/account/sessions/oauth2/mock/redirect");
  assert.equal(relayed.searchParams.get("project"), project);
  assert.equal(relayed.searchParams.get("projectId"), null);
  assert.equal(relayed.searchParams.get("code"), "synthetic-code");
  const formPost = await request(
    project,
    "POST",
    "/account/sessions/oauth2/callback/mock/account-auth-proof?code=ignored-query",
    {
      contentType: "application/x-www-form-urlencoded",
      body: "code=synthetic-body&state=form-state",
      status: 301,
    },
  );
  const posted = new URL(formPost.location);
  assert.equal(posted.searchParams.get("code"), "synthetic-body");
  assert.equal(posted.searchParams.get("state"), "form-state");
  const oversizedCode = await request(
    project,
    "GET",
    `/account/sessions/oauth2/callback/mock/${project}?code=${"x".repeat(2049)}`,
    { status: 400 },
  );
  assert.equal(oversizedCode.body.type, "general_argument_invalid");

  const unboundJar = {};
  const unboundStart = await oauthStart("session", "mock", project, { jar: unboundJar });
  const unboundState = new URL(unboundStart.location).searchParams.get("state");
  const unbound = await request(
    project,
    "GET",
    `/account/sessions/oauth2/mock/redirect?state=${encodeURIComponent(unboundState)}`,
    { status: 301 },
  );
  assert.match(unbound.location, /^http:\/\/localhost\/v1\/mock\/tests\/general\/oauth2\/failure/);
  assert.match(unbound.location, /user_oauth2_state_invalid/);
  assert.match(unbound.location, /\?state=proof&error=[^&#]+#$/, "failure redirect keeps the reference order and fragment");

  const errorJar = {};
  const errorStart = await oauthStart("session", "mock", project, { jar: errorJar });
  const errorState = new URL(errorStart.location).searchParams.get("state");
  const providerError = await request(
    project,
    "GET",
    `/account/sessions/oauth2/mock/redirect?state=${encodeURIComponent(errorState)}&error=access_denied&error_description=Cancelled`,
    { cookie: cookieHeader(errorJar), status: 301 },
  );
  assert.match(providerError.location, /user_oauth2_provider_error/);
  assert.match(providerError.location, /access_denied/);

  const isolationState = new URL(errorStart.location).searchParams.get("state");
  const crossProjectCallback = await request(
    other,
    "GET",
    `/account/sessions/oauth2/mock/redirect?state=${encodeURIComponent(isolationState)}`,
    { cookie: cookieHeader(errorJar), status: 401 },
  );
  assert.equal(crossProjectCallback.body.type, "user_oauth2_state_invalid");
  passed("oauth2_callback_case_validation_state_binding_and_project_isolation");

  // --- OAuth2 custom address token and profile ---------------------------
  const customJar = {};
  const customStart = await oauthStart("token", "auth0", project, { jar: customJar });
  assert.equal(customStart.status, 301);
  const customLocation = new URL(customStart.location);
  assert.equal(customLocation.host, customDomain);
  assert.equal(customLocation.pathname, "/authorize");
  assert.equal(customLocation.searchParams.get("client_id"), "custom-client");
  const customState = customLocation.searchParams.get("state");
  assert.ok(customState);
  const customCallback = await request(
    project,
    "GET",
    `/account/sessions/oauth2/callback/auth0/${project}?code=custom-code&state=${encodeURIComponent(customState)}`,
    { status: 301 },
  );
  const customComplete = await follow(customCallback.location, customJar);
  assert.equal(customComplete.status, 301);
  const customSuccess = new URL(customComplete.location);
  assert.equal(customSuccess.origin + customSuccess.pathname, success);
  const customSecret = customSuccess.searchParams.get("secret");
  const customUser = customSuccess.searchParams.get("userId");
  assert.ok(customSecret && customUser);
  assert.ok(customRequests.some((entry) => entry.url.startsWith(`https://${customDomain}/oauth/token`)));
  assert.ok(customRequests.some((entry) => entry.url.startsWith(`https://${customDomain}/userinfo`)));
  const customSession = await request(project, "POST", "/account/sessions/token", {
    json: { userId: customUser, secret: customSecret },
    status: 201,
  });
  // Session.php marks `secret` sensitive: a guest redemption answers "" and the
  // credential travels in the session cookie only.
  assert.equal(customSession.body.secret, "");
  const customCookie = `a_session_${project}=${cookiesOf(customSession)[`a_session_${project}`]}`;
  const customAccount = await request(project, "GET", "/account", { cookie: customCookie });
  assert.equal(customAccount.body.name, "Custom User");
  assert.equal(customAccount.body.email, "custom@example.test");
  assert.equal(customAccount.body.emailVerification, true);
  const customIdentities = await request(project, "GET", "/account/identities", {
    cookie: customCookie,
  });
  const identity = customIdentities.body.identities.find((entry) => entry.provider === "auth0");
  assert.ok(identity);
  assert.equal(identity.providerUid, "custom-user");
  assert.equal(identity.providerEmail, "custom@example.test");
  const customCurrent = await request(project, "GET", "/account/sessions/current", {
    cookie: customCookie,
  });
  assert.equal(customCurrent.body.provider, "auth0");
  assert.equal(customCurrent.body.providerRefreshToken, "custom-refresh");
  const customReplay = await request(project, "POST", "/account/sessions/token", {
    json: { userId: customUser, secret: customSecret },
    status: 401,
  });
  assert.equal(customReplay.body.type, "user_invalid_token");
  await request(project, "DELETE", "/account/sessions/current", { cookie: customCookie, status: 204 });
  await request(project, "GET", "/account", { cookie: customCookie, status: 401 });
  passed("oauth2_custom_address_token_and_userinfo_update_the_profile");

  // --- Documented SMS refusal --------------------------------------------
  await runtime.dispose();
  runtime = new Miniflare(
    convertV4MiniflareOptions({
      ...configuration({
        APP_LOCALE: "en",
        _APP_ENV: "development",
        _APP_OPTIONS_FORCE_HTTPS: "disabled",
        _APP_OPTIONS_ABUSE: "disabled",
        _APP_OPENSSL_KEY_V1: opensslKey,
        _APP_OPENSSL_KEY_CURRENT: "1",
        _APP_PWNED_PASSWORDS_DSN: "mock://localhost",
        AUTH_EMAIL_FROM: "proof@localhost.test",
        _APP_CONSOLE_URL: "http://localhost",
      }),
    }),
  );
  const disabledToken = await request(project, "POST", "/account/tokens/phone", {
    json: { userId: "unique()", phone: "+12025550112" },
    status: 503,
  });
  assert.equal(disabledToken.body.type, "general_phone_disabled");
  const disabledAlias = await request(project, "POST", "/account/sessions/phone", {
    json: { userId: "unique()", phone: "+12025550112" },
    status: 503,
  });
  assert.equal(disabledAlias.body.type, "general_phone_disabled");
  const disabledVerification = await request(project, "POST", "/account/verifications/phone", {
    cookie: phoneSession.cookie,
    status: 503,
  });
  assert.equal(disabledVerification.body.type, "general_phone_disabled");
  passed("phone_routes_refuse_with_general_phone_disabled_without_a_provider");

  console.log(JSON.stringify({ results, customRequests: customRequests.length }, null, 2));
  process.exit(0);
} catch (error) {
  console.error(error);
  console.log(JSON.stringify({ results, status: "failed" }, null, 2));
  process.exit(1);
} finally {
  await runtime?.dispose?.();
}