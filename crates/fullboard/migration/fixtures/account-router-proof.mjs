// HTTP account router proof.
//
// Exercises the cross-cutting rules `worker/src/account.rs` owns, without
// needing an imported fixture: route-table admission and method handling,
// credential precedence, account status gates, scope refusals (401 vs 403),
// tenant isolation, the reference `impersonation` label matrix, and the private
// cache policy on personal account responses.
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/account-router-proof.mjs \
//     crates/fullboard/worker/build
//
// The proof migrates an in-memory D1, seeds two tenants (plus disabled-service
// and REST-off tenants), and exits non-zero on the first failed assertion. It
// prints one final JSON report listing every passed scenario.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sessionCredential, sha256, signJwt } from "./worker-harness.mjs";

const [bundle] = process.argv.slice(2);
if (!bundle) {
  throw new Error("Usage: node account-router-proof.mjs <worker bundle directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "router-a";
const projectB = "router-b";
const projectDisabledAccount = "router-account-off";
const projectRestOff = "router-rest-off";
const signingKey = "account-router-proof-signing-key";
const stamp = "2026-01-01T00:00:00.000Z";
const now = Date.now();
const nowSeconds = Math.floor(now / 1000);
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "account-router-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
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
    queueProducers: { EVENTS: "account-router-events" },
    queueConsumers: { "account-router-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: signingKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_SMS_PROVIDER: "mock",
      AUTH_EMAIL_FROM: "proof@localhost.test",
      _APP_CONSOLE_URL: "http://localhost",
    },
  }),
);

function profile(id, { email = `${id}@router.test`, emailVerification = true, impersonator = false, status = true } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    registration: stamp,
    status,
    labels: [],
    passwordUpdate: "",
    email,
    phone: "",
    emailVerification,
    phoneVerification: false,
    mfa: false,
    prefs: {},
    targets: [],
    accessedAt: stamp,
    impersonator,
    impersonatorUserId: null,
  };
}

function cookie(project, user, secret) {
  return `a_session_${project}=${encodeURIComponent(sessionCredential(user, secret))}`;
}

function bearer(project, user, secret) {
  return sessionCredential(user, secret);
}

function jwt(claims) {
  return signJwt(claims, signingKey);
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const [id, account, rest] of [
    [projectA, 1, 1],
    [projectB, 1, 1],
    [projectDisabledAccount, 0, 1],
    [projectRestOff, 1, 0],
  ]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) " +
        "VALUES(?,?,1,1,?,'{}','{}','{}')",
      id,
      rest,
      account,
    );
  }

  async function addUser(
    project,
    id,
    { email, emailVerification = true, impersonator = false, enabled = 1, reset = 0, minimumFactors = 1, prefs = {} } = {},
  ) {
    const value = profile(id, { email: email ?? `${id}@${project}.test`, emailVerification, impersonator });
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,membership_roles,email) " +
        "VALUES(?,?,?,?,?,?,?,'[]',?)",
      project,
      id,
      enabled,
      reset,
      minimumFactors,
      JSON.stringify(prefs),
      JSON.stringify(value),
      value.email,
    );
  }

  async function addSession(project, user, id, secret, { factors = 1, expiresAt = now + 86_400_000 } = {}) {
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) VALUES(?,?,?,?,?,?,?, '{}')",
      project,
      user,
      id,
      sha256(secret),
      now - 60_000,
      expiresAt,
      factors,
    );
  }

  async function addKey(project, secret, scopes) {
    await exec(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,'{}')",
      project,
      `key-${sha256(secret).slice(0, 12)}`,
      sha256(secret),
      JSON.stringify(scopes),
    );
  }

  async function request(
    method,
    path,
    { project = projectA, session, sessionHeader, key, token, headers = {}, body, rawBody, status = null } = {},
  ) {
    const outgoing = { "x-appwrite-project": project, ...headers };
    if (session) outgoing.cookie = session;
    if (sessionHeader) outgoing["x-appwrite-session"] = sessionHeader;
    if (key) outgoing["x-appwrite-key"] = key;
    if (token) outgoing["x-appwrite-jwt"] = token;
    let payload;
    if (rawBody !== undefined) {
      payload = rawBody;
    } else if (body !== undefined) {
      outgoing["content-type"] = "application/json";
      payload = JSON.stringify(body);
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: outgoing,
      body: payload,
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

  function expect(response, status, type, label) {
    assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
    if (type) {
      assert.equal(response.body?.type, type, `${label}: expected ${type}: ${response.text}`);
    }
    passed(label);
    return response;
  }

  function admitted(response, label) {
    assert.notEqual(
      response.body?.type,
      "general_route_not_found",
      `${label}: expected an account route, got ${response.status}: ${response.text}`,
    );
    passed(label);
    return response;
  }

  function cacheControl(response) {
    return response.headers.get("cache-control") ?? "";
  }

  // ---- fixtures -----------------------------------------------------------

  await addUser(projectA, "alpha", { prefs: { tenant: "a" } });
  await addUser(projectA, "beta", { prefs: { tenant: "a" } });
  await addUser(projectA, "unverified", { emailVerification: false });
  await addUser(projectA, "blocked", { enabled: 0 });
  await addUser(projectA, "reset", { reset: 1 });
  await addUser(projectA, "mfa-pending", { minimumFactors: 2 });
  await addUser(projectA, "impersonator", { impersonator: true });
  await addUser(projectA, "target", { email: "target@router.test" });
  await addUser(projectA, "blocked-target", { enabled: 0 });
  await addUser(projectA, "plain-actor");
  await addUser(projectA, "shared", { email: "shared-a@router.test", prefs: { tenant: "a" } });
  await addUser(projectA, "isolation", { email: "isolation-a@router.test" });
  await addUser(projectB, "shared", { email: "shared-b@router.test", prefs: { tenant: "a" } });
  await addUser(projectB, "isolation", { email: "isolation-b@router.test" });
  await addUser(projectB, "cross-target");

  await addSession(projectA, "alpha", "alpha-session", "alpha-secret");
  await addSession(projectA, "beta", "beta-session", "beta-secret");
  await addSession(projectA, "unverified", "unverified-session", "unverified-secret");
  await addSession(projectA, "blocked", "blocked-session", "blocked-secret");
  await addSession(projectA, "reset", "reset-session", "reset-secret");
  await addSession(projectA, "mfa-pending", "mfa-session", "mfa-secret", { factors: 1 });
  await addSession(projectA, "impersonator", "actor-main", "actor-main-secret");
  await addSession(projectA, "impersonator", "actor-extra", "actor-extra-secret");
  await addSession(projectA, "target", "target-session", "target-secret");
  await addSession(projectA, "plain-actor", "plain-session", "plain-secret");
  await addSession(projectA, "shared", "shared-a-session", "shared-a-secret");
  await addSession(projectA, "isolation", "isolation-a-session", "isolation-a-secret");
  await addSession(projectB, "shared", "shared-b-session", "shared-b-secret");
  await addSession(projectB, "isolation", "isolation-b-session", "isolation-b-secret");
  await addSession(projectA, "alpha", "alpha-expired", "alpha-expired-secret", { expiresAt: now - 1_000 });

  const alphaCookie = cookie(projectA, "alpha", "alpha-secret");
  const betaCookie = cookie(projectA, "beta", "beta-secret");
  const alphaB = bearer(projectA, "alpha", "alpha-secret");
  const actorCookie = cookie(projectA, "impersonator", "actor-main-secret");
  const targetCookie = cookie(projectA, "target", "target-secret");
  const byId = { "x-appwrite-impersonate-user-id": "target" };
  const byEmail = { "x-appwrite-impersonate-user-email": "target@router.test" };

  await addKey(projectA, "standard_router_read", ["users.read", "sessions.read"]);
  await addKey(projectA, "standard_router_account", ["account", "users.read", "sessions.read", "sessions.write"]);

  // ---- route table and method handling ------------------------------------

  admitted(await request("GET", "/v1/account"), "route_guest_account_admitted");
  admitted(await request("GET", "/v1/account/prefs"), "route_prefs_read_admitted");
  admitted(await request("PATCH", "/v1/account/prefs", { body: { prefs: {} } }), "route_prefs_write_admitted");
  admitted(await request("POST", "/v1/account/jwts"), "route_jwts_admitted");
  admitted(await request("POST", "/v1/account/jwt"), "route_jwt_alias_admitted");
  admitted(await request("GET", "/v1/account/sessions"), "route_sessions_admitted");
  admitted(await request("GET", "/v1/account/sessions/current"), "route_session_id_admitted");
  admitted(await request("GET", "/v1/account/mfa/factors"), "route_mfa_factors_admitted");
  admitted(await request("GET", "/v1/account/mfa/recovery-codes"), "route_mfa_recovery_admitted");
  admitted(await request("POST", "/v1/account/mfa/challenges", { body: { factor: "totp" } }), "route_mfa_challenge_admitted");
  admitted(await request("PATCH", "/v1/account/mfa", { body: { mfa: false } }), "route_mfa_update_admitted");
  admitted(await request("GET", "/v1/account/devices/current"), "route_device_read_admitted");
  admitted(await request("GET", "/v1/account/identities"), "route_identities_admitted");
  admitted(await request("GET", "/v1/account/memberships"), "route_memberships_admitted");
  admitted(await request("POST", "/v1/account/sessions/email", { body: {} }), "route_email_login_admitted");
  admitted(await request("POST", "/v1/account/sessions/anonymous"), "route_anonymous_login_admitted");
  admitted(await request("GET", "/v1/account/passkeys"), "route_passkeys_admitted");
  admitted(await request("POST", "/v1/account/tokens/email", { body: {} }), "route_email_token_admitted");

  expect(await request("OPTIONS", "/v1/account", { headers: { origin: "http://localhost" } }), 204, null, "options_account_preflight");
  expect(await request("OPTIONS", "/v1/account/prefs", { headers: { origin: "http://localhost" } }), 204, null, "options_prefs_preflight");

  for (const [method, path] of [
    ["PUT", "/v1/account"],
    ["PATCH", "/v1/account"],
    ["POST", "/v1/account/prefs"],
    ["GET", "/v1/account/name"],
    ["DELETE", "/v1/account/prefs"],
    ["POST", "/v1/account/status"],
    ["GET", "/v1/account/does-not-exist"],
    ["GET", "/v1/account/sessions/current/extra"],
  ]) {
    const response = await request(method, path);
    assert.equal(response.status, 404, `${method} ${path}: expected 404, got ${response.status}: ${response.text}`);
    assert.equal(response.body?.type, "general_route_not_found", `${method} ${path}: ${response.text}`);
    passed(`method_refused_${method.toLowerCase()}_${path.replaceAll("/", "_")}`);
  }

  // ---- credential precedence ---------------------------------------------

  let response = await request("GET", "/v1/account", { session: alphaCookie });
  console.log("DEBUG account", response.status, response.text);
  assert.equal(response.body.$id, "alpha", "session cookie authenticates");
  passed("auth_session_cookie");

  response = await request("GET", "/v1/account", { sessionHeader: alphaB });
  assert.equal(response.body.$id, "alpha", "X-Appwrite-Session authenticates");
  passed("auth_session_header");

  response = await request("GET", "/v1/account", { session: alphaCookie, sessionHeader: bearer(projectA, "beta", "beta-secret") });
  assert.equal(response.body.$id, "alpha", "the cookie wins over the session header");
  passed("auth_cookie_precedes_session_header");

  response = await request("GET", "/v1/account", { session: `a_session_${projectA}_legacy=${encodeURIComponent(alphaB)}` });
  assert.equal(response.body.$id, "alpha", "the legacy cookie authenticates");
  passed("auth_legacy_cookie");

  response = await request("GET", "/v1/account", {
    headers: { "x-fallback-cookies": JSON.stringify({ [`a_session_${projectA}`]: alphaB }) },
  });
  assert.equal(response.body.$id, "alpha", "the fallback cookie authenticates");
  passed("auth_fallback_cookie");

  expect(await request("GET", "/v1/account", { key: "standard_router_read" }), 401, "general_unauthorized_scope", "auth_key_never_gets_account");
  expect(
    await request("GET", "/v1/account", { key: "standard_router_read", session: alphaCookie }),
    401,
    "general_unauthorized_scope",
    "auth_key_precedes_session_cookie",
  );
  expect(
    await request("GET", "/v1/account", { headers: { authorization: "Bearer synthetic" } }),
    501,
    "user_auth_method_unsupported",
    "auth_authorization_header_refused",
  );

  const alphaJwt = jwt({ projectId: projectA, userId: "alpha", sessionId: "alpha-session", iat: nowSeconds, exp: nowSeconds + 600 });
  response = await request("GET", "/v1/account", { token: alphaJwt });
  assert.equal(response.body.$id, "alpha", "the project-bound JWT authenticates");
  passed("auth_jwt");

  expect(
    await request("GET", "/v1/account", { token: alphaJwt, session: alphaCookie }),
    403,
    "user_jwt_and_cookie_set",
    "auth_jwt_and_cookie_refused",
  );
  expect(
    await request("GET", "/v1/account", { token: alphaJwt, key: "standard_router_read" }),
    401,
    "general_unauthorized_scope",
    "auth_key_precedes_jwt",
  );
  expect(
    await request("GET", "/v1/account", { token: "not-a-jwt" }),
    401,
    "user_jwt_invalid",
    "auth_malformed_jwt_refused",
  );
  expect(
    await request("GET", "/v1/account", {
      token: signJwt(
        { projectId: projectA, userId: "alpha", sessionId: "alpha-session", iat: nowSeconds, exp: nowSeconds + 600 },
        "wrong-instance-key",
      ),
    }),
    401,
    "user_jwt_invalid",
    "auth_foreign_signing_key_refused",
  );
  expect(
    await request("GET", "/v1/account", {
      token: jwt({ projectId: projectB, userId: "alpha", sessionId: "alpha-session", iat: nowSeconds, exp: nowSeconds + 600 }),
    }),
    401,
    "general_unauthorized_scope",
    "auth_jwt_for_another_project_refused",
  );
  response = await request("GET", "/v1/account", {
    token: jwt({ projectId: projectA, userId: "alpha", sessionId: "", iat: nowSeconds, exp: nowSeconds + 600 }),
  });
  assert.equal(response.body.$id, "alpha", "a project-bound stateless JWT authenticates");
  passed("auth_stateless_jwt");

  expect(
    await request("GET", "/v1/account", {
      token: jwt({ userId: "alpha", sessionId: "", iat: nowSeconds, exp: nowSeconds + 600 }),
    }),
    401,
    "general_unauthorized_scope",
    "auth_legacy_jwt_without_session_refused",
  );
  expect(await request("GET", "/v1/account"), 401, "general_unauthorized_scope", "auth_guest_refused");

  // ---- account status gates ----------------------------------------------

  expect(
    await request("GET", "/v1/account", { session: cookie(projectA, "blocked", "blocked-secret") }),
    403,
    "user_blocked",
    "status_blocked_refused",
  );
  expect(
    await request("GET", "/v1/account", { session: cookie(projectA, "reset", "reset-secret") }),
    412,
    "user_password_reset_required",
    "status_password_reset_refused",
  );
  expect(
    await request("GET", "/v1/account", { session: cookie(projectA, "mfa-pending", "mfa-secret") }),
    401,
    "user_more_factors_required",
    "status_more_factors_refused",
  );
  response = await request("GET", "/v1/account", { session: cookie(projectA, "unverified", "unverified-secret") });
  assert.equal(response.body.emailVerification, false, "unverified contact data is not an access denial");
  passed("status_unverified_allowed");

  expect(
    await request("GET", "/v1/account", { session: cookie(projectA, "alpha", "alpha-expired-secret") }),
    401,
    "general_unauthorized_scope",
    "status_expired_session_refused",
  );
  expect(
    await request("GET", "/v1/account", {
      token: jwt({ projectId: projectA, userId: "alpha", sessionId: "alpha-session", iat: nowSeconds - 7200, exp: nowSeconds - 3600 }),
    }),
    401,
    "user_jwt_invalid",
    "status_expired_jwt_refused",
  );
  expect(
    await request("GET", "/v1/account", {
      token: jwt({ projectId: projectA, userId: "blocked", sessionId: "blocked-session", iat: nowSeconds, exp: nowSeconds + 600 }),
    }),
    403,
    "user_blocked",
    "status_blocked_jwt_refused",
  );
  expect(
    await request("PATCH", "/v1/account/name", {
      session: cookie(projectA, "blocked", "blocked-secret"),
      body: { name: "Changed" },
    }),
    403,
    "user_blocked",
    "status_blocked_write_refused",
  );
  expect(
    await request("GET", "/v1/account", { project: projectDisabledAccount, session: alphaCookie }),
    403,
    "general_service_disabled",
    "status_account_service_disabled",
  );
  expect(
    await request("GET", "/v1/account", { project: projectRestOff, session: alphaCookie }),
    403,
    "general_api_disabled",
    "status_rest_disabled",
  );

  // ---- scope checks -------------------------------------------------------

  expect(
    await request("GET", "/v1/account", { key: "standard_router_account" }),
    401,
    "general_unauthorized_scope",
    "scope_key_cannot_hold_account",
  );
  expect(
    await request("GET", "/v1/account/mfa/factors", { key: "standard_router_account" }),
    401,
    "general_unauthorized_scope",
    "scope_key_cannot_hold_account_mfa",
  );
  for (const [method, path] of [
    ["DELETE", "/v1/account"],
    ["PATCH", "/v1/account/status"],
    ["POST", "/v1/account/jwts"],
    ["GET", "/v1/account/sessions"],
  ]) {
    expect(await request(method, path), 401, "general_unauthorized_scope", `scope_guest_${method.toLowerCase()}_${path.replaceAll("/", "_")}`);
  }

  // ---- tenant isolation ---------------------------------------------------

  const sharedA = cookie(projectA, "shared", "shared-a-secret");
  response = await request("GET", "/v1/account", { session: sharedA });
  assert.equal(response.body.email, "shared-a@router.test", "project A resolves its own account row");
  passed("isolation_same_id_reads_own_tenant");

  expect(
    await request("GET", "/v1/account", { project: projectB, sessionHeader: bearer(projectA, "shared", "shared-a-secret") }),
    401,
    "general_unauthorized_scope",
    "isolation_tenant_a_session_refused_on_tenant_b",
  );

  response = await request("GET", "/v1/account/prefs", { session: cookie(projectA, "shared", "shared-a-secret") });
  assert.equal(response.body.tenant, "a", "tenant A prefs");
  const sharedB = await request("GET", "/v1/account/prefs", { project: projectB, session: cookie(projectB, "shared", "shared-b-secret") });
  assert.equal(sharedB.body.tenant, "a", "tenant B has the same seeded prefs");
  await request("PATCH", "/v1/account/prefs", { session: sharedA, body: { prefs: { tenant: "a-updated" } } });
  const afterWriteB = await request("GET", "/v1/account/prefs", { project: projectB, session: cookie(projectB, "shared", "shared-b-secret") });
  assert.equal(afterWriteB.body.tenant, "a", "a tenant A prefs write does not touch tenant B");
  passed("isolation_prefs_write_scoped");

  expect(
    await request("PATCH", "/v1/account/name", {
      project: projectB,
      sessionHeader: bearer(projectA, "shared", "shared-a-secret"),
      body: { name: "Cross Tenant" },
    }),
    401,
    "general_unauthorized_scope",
    "isolation_cross_tenant_write_refused",
  );

  response = await request("DELETE", "/v1/account", { session: cookie(projectA, "isolation", "isolation-a-secret") });
  assert.equal(response.status, 204, `tenant A account delete: ${response.text}`);
  const remainingB = await db
    .prepare("SELECT email FROM platform_users WHERE project_id=? AND id=?")
    .bind(projectB, "isolation")
    .first();
  assert.equal(remainingB.email, "isolation-b@router.test", "tenant B keeps its same-id account");
  passed("isolation_delete_stays_in_tenant");

  // ---- impersonation matrix ----------------------------------------------

  response = await request("GET", "/v1/account", { session: actorCookie, headers: byId });
  assert.equal(response.body.$id, "target", "the impersonated read returns the target");
  assert.equal(response.body.impersonatorUserId, "impersonator", "the actor is reported");
  passed("impersonation_read_by_id");

  response = await request("GET", "/v1/account", { session: actorCookie, headers: byEmail });
  assert.equal(response.body.$id, "target", "the impersonated read resolves an e-mail");
  passed("impersonation_read_by_email");

  response = await request("GET", "/v1/account", {
    session: actorCookie,
    headers: { "x-appwrite-impersonate-user-id": "missing-target" },
  });
  assert.equal(response.body.$id, "impersonator", "an unknown target falls back to the actor");
  passed("impersonation_unknown_target_falls_back");

  response = await request("GET", "/v1/account", {
    session: actorCookie,
    headers: { "x-appwrite-impersonate-user-id": "cross-target" },
  });
  assert.equal(response.body.$id, "impersonator", "a target from another tenant falls back to the actor");
  passed("impersonation_cross_tenant_target_falls_back");

  expect(
    await request("GET", "/v1/account", {
      session: actorCookie,
      headers: { "x-appwrite-impersonate-user-id": "blocked-target" },
    }),
    403,
    "user_blocked",
    "impersonation_blocked_target_refused",
  );

  for (const [method, path, body] of [
    ["PATCH", "/v1/account/name", { name: "Impersonated" }],
    ["PATCH", "/v1/account/prefs", { prefs: { impersonated: true } }],
    ["PATCH", "/v1/account/email", { email: "nope@router.test", password: "x" }],
    ["PATCH", "/v1/account/password", { password: "Synthetic-pass-1234", oldPassword: "x" }],
    ["DELETE", "/v1/account", undefined],
    ["PATCH", "/v1/account/sessions/actor-extra", { provider: "email" }],
    ["DELETE", "/v1/account/sessions", undefined],
    ["PATCH", "/v1/account/mfa", { mfa: false }],
    ["POST", "/v1/account/mfa/authenticators/totp", undefined],
  ]) {
    expect(
      await request(method, path, { session: actorCookie, headers: byId, body }),
      403,
      "user_impersonation_read_only",
      `impersonation_write_refused_${method.toLowerCase()}_${path.replaceAll("/", "_")}`,
    );
  }

  expect(
    await request("GET", "/v1/account/mfa/recovery-codes", { session: actorCookie, headers: byId }),
    403,
    "user_impersonation_read_only",
    "impersonation_recovery_codes_denied_even_on_get",
  );

  response = await request("GET", "/v1/account/sessions", { session: actorCookie, headers: byId });
  assert.equal(response.status, 200, `impersonated session read: ${response.text}`);
  assert.ok(
    response.body.sessions.every((session) => session.userId === "target"),
    "the session list belongs to the target",
  );
  passed("impersonation_session_read_uses_target");

  response = await request("POST", "/v1/account/jwts", { session: actorCookie, headers: byId, body: {} });
  assert.equal(response.status, 201, `impersonated JWT mint: ${response.text}`);
  const [header, payload] = response.body.jwt.split(".");
  const claims = JSON.parse(Buffer.from(payload, "base64url").toString());
  assert.equal(claims.userId, "impersonator", "the minted JWT belongs to the impersonator");
  const actorJwt = await request("GET", "/v1/account", { token: response.body.jwt });
  assert.equal(actorJwt.body.$id, "impersonator", "the minted JWT authenticates the actor");
  passed("impersonation_jwt_mints_for_actor");

  response = await request("DELETE", "/v1/account/sessions/actor-extra", { session: actorCookie, headers: byId });
  assert.equal(response.status, 204, `impersonated single session delete: ${response.text}`);
  const actorExtra = await db
    .prepare("SELECT id FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(projectA, "impersonator", "actor-extra")
    .first();
  assert.equal(actorExtra, null, "the impersonator's own session was deleted");
  const targetSession = await db
    .prepare("SELECT id FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(projectA, "target", "target-session")
    .first();
  assert.equal(targetSession.id, "target-session", "the target's session is untouched");
  passed("impersonation_single_session_delete_uses_actor");

  const actorJwtToken = jwt({
    projectId: projectA,
    userId: "impersonator",
    sessionId: "actor-main",
    iat: nowSeconds,
    exp: nowSeconds + 600,
  });
  response = await request("GET", "/v1/account", { token: actorJwtToken, headers: byId });
  assert.equal(response.body.$id, "target", "a JWT actor can impersonate for reads");
  passed("impersonation_jwt_read");
  expect(
    await request("POST", "/v1/account/jwts", { token: actorJwtToken, headers: byId, body: {} }),
    401,
    "user_unauthorized",
    "impersonation_jwt_cannot_recover_actor_credential",
  );

  response = await request("PATCH", "/v1/account/name", {
    session: cookie(projectA, "plain-actor", "plain-secret"),
    headers: byId,
    body: { name: "Selector Ignored" },
  });
  assert.equal(response.body.$id, "plain-actor", "a non-impersonator's write stays their own");
  assert.equal(response.body.name, "Selector Ignored", "a non-impersonator's selector is ignored");
  passed("impersonation_selector_ignored_for_non_impersonator");

  // ---- private cache policy ----------------------------------------------

  for (const [label, response] of [
    ["account", await request("GET", "/v1/account", { session: alphaCookie })],
    ["prefs_read", await request("GET", "/v1/account/prefs", { session: alphaCookie })],
    ["prefs_write", await request("PATCH", "/v1/account/prefs", { session: alphaCookie, body: { prefs: { theme: "dark" } } })],
    ["identities", await request("GET", "/v1/account/identities", { session: alphaCookie })],
  ]) {
    assert.equal(cacheControl(response), "private, no-store", `${label}: cache-control is private, no-store`);
    assert.match(response.headers.get("vary") ?? "", /(^|,\s*)Origin($|,)/i, `${label}: Vary includes Origin`);
    assert.doesNotMatch(cacheControl(response), /public/i, `${label}: never public`);
    passed(`cache_${label}_private_no_store`);
  }

  const guestError = await request("GET", "/v1/account");
  assert.match(cacheControl(guestError), /no-store/, "error responses are no-store");
  passed("cache_error_no_store");

  // ---- consistent error mapping ------------------------------------------

  expect(
    await request("PATCH", "/v1/account/prefs", { session: alphaCookie, body: { prefs: "not-an-object" } }),
    400,
    "general_argument_invalid",
    "error_invalid_prefs",
  );
  expect(
    await request("PATCH", "/v1/account/name", { session: alphaCookie, rawBody: "name=x", headers: { "content-type": "text/plain" } }),
    400,
    "general_argument_invalid",
    "error_expected_json_body",
  );
  expect(
    await request("GET", "/v1/account", { headers: { "x-appwrite-mode": "admin" }, key: "standard_router_read" }),
    501,
    "user_auth_method_unsupported",
    "error_admin_mode_rejects_key",
  );
  expect(
    await request("GET", "/v1/account?mode=admin", { session: alphaCookie }),
    401,
    "general_unauthorized_scope",
    "error_admin_mode_cannot_use_account_scope",
  );

  console.log(JSON.stringify({ suite: "account-router-proof", project: projectA, scenarios }, null, 2));
} catch (error) {
  console.error("account-router-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}