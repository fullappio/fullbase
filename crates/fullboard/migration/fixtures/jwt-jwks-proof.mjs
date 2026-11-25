// JWT and JWKS proof.
//
// Boots the Worker on a freshly migrated local D1 and exercises the two token
// systems the Worker owns:
//
//   * Platform JWTs (`/v1/account/jwts`, `/v1/users/:userId/jwts`) — HS256
//     signing with `_APP_OPENSSL_KEY_CURRENT`, verification against every
//     accepted key from `_APP_OPENSSL_KEY_OLDEST`, the exact reference claim
//     shape, project/session binding, claim-based expiry/nbf/iat checks, key
//     rotation, revocation, double-auth refusal, admin-session minting, and
//     the rule that `iss`, `aud`, `scopes` or `roles` claims grant nothing.
//   * OIDC JWKS (the development mock) — the reference document shape, public
//     members only, `kid` selection, rotation, loopback/development gating and
//     the fact that platform JWTs have no public key set at all.
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/jwt-jwks-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-jwt-state
//
// The fixtures directory is applied to the state before the Worker starts, so
// the run does not depend on a pre-populated database. The real-provider JWKS
// cache (`platform_oidc_jwks`) is exercised by the native OIDC scenarios; the
// mock route deliberately reads its key from the binding so a rotation is
// observable immediately.

import assert from "node:assert/strict";
import {
  createHash,
  createHmac,
  createPublicKey,
  generateKeyPairSync,
  verify as verifySignature,
} from "node:crypto";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, signJwt } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node jwt-jwks-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "jwt-jwks-proof-a";
const projectB = "jwt-jwks-proof-b";
const consoleProject = "console";
const stamp = "2026-01-01T00:00:00.000Z";
const keyA = "standard_jwt_jwks_proof_a";
const keyB = "standard_jwt_jwks_proof_b";
const instanceKeyV1 = "synthetic-jwt-jwks-proof-instance-key-v1";
const instanceKeyV2 = "synthetic-jwt-jwks-proof-instance-key-v2";
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "jwt-jwks-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};

// A separate state per run: a previous failure must not leak rows into this one.
rmSync(dataDirectory, { recursive: true, force: true });

let runtime;
let db;
let queueSequence = 0;

function start(extraBindings = {}) {
  if (runtime) {
    throw new Error("dispose the previous runtime before starting another");
  }
  queueSequence += 1;
  const queue = `jwt-jwks-proof-events-${queueSequence}`;
  runtime = new Miniflare(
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
      queueProducers: { EVENTS: queue },
      queueConsumers: { [queue]: { maxBatchSize: 20, maxBatchTimeout: 1 } },
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        _APP_ENV: "development",
        _APP_OPTIONS_FORCE_HTTPS: "disabled",
        _APP_OPTIONS_ABUSE: "disabled",
        _APP_OPENSSL_KEY_V1: instanceKeyV1,
        _APP_OPENSSL_KEY_CURRENT: "1",
        ...extraBindings,
      },
    }),
  );
  return runtime.getD1Database("PLATFORM").then((handle) => {
    db = handle;
  });
}

async function stop() {
  if (!runtime) return;
  await runtime.dispose();
  runtime = undefined;
  db = undefined;
}

function credential(user, secret) {
  return Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

function sessionCookie(project, encoded) {
  return `a_session_${project}=${encodeURIComponent(encoded)}`;
}

async function request(method, path, options = {}) {
  const { project = projectA, key, session, jwt, mode, headers = {}, body, host = "127.0.0.1" } = options;
  const merged = { ...headers };
  if (project !== null) merged["x-appwrite-project"] = project;
  if (key) merged["x-appwrite-key"] = key;
  if (session) merged["x-appwrite-session"] = session;
  if (jwt) merged["x-appwrite-jwt"] = jwt;
  if (mode) merged["x-appwrite-mode"] = mode;
  let payload;
  if (body !== undefined) {
    merged["content-type"] = "application/json";
    payload = JSON.stringify(body);
  }
  const response = await runtime.dispatchFetch(`http://${host}${path}`, {
    method,
    headers: merged,
    body: payload,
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

function decodeJwt(token) {
  const parts = token.split(".");
  assert.equal(parts.length, 3, "a JWT has three segments");
  return {
    header: JSON.parse(Buffer.from(parts[0], "base64url").toString("utf8")),
    payload: JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8")),
    signingInput: `${parts[0]}.${parts[1]}`,
    signature: parts[2],
  };
}

function signedBy(token, key) {
  const { signingInput, signature } = decodeJwt(token);
  return createHmac("sha256", key).update(signingInput).digest("base64url") === signature;
}

function expectError(response, status, type, scenario) {
  assert.equal(response.status, status, `${scenario}: ${response.status} ${response.text}`);
  assert.equal(response.json?.type, type, `${scenario}: ${response.text}`);
}

function profile(id, { email = `${id}@example.test`, enabled = true } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email,
    registration: stamp,
    status: enabled,
    labels: [],
    passwordUpdate: stamp,
    phone: "",
    emailVerification: true,
    phoneVerification: false,
    mfa: false,
    prefs: {},
    targets: [],
    accessedAt: stamp,
    impersonator: false,
  };
}

async function addUser(project, id, options = {}) {
  const value = profile(id, options);
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile," +
        "membership_roles,email) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      id,
      options.enabled === false ? 0 : 1,
      options.reset ? 1 : 0,
      options.minimumFactors ?? 1,
      "{}",
      JSON.stringify(value),
      "[]",
      value.email,
    )
    .run();
  return value;
}

async function addSession(project, user, { id, secret, createdAt = Date.now() - 2000, expiresAt = Date.now() + 86_400_000, factors = 1 }) {
  const model = JSON.stringify({
    $id: id,
    $createdAt: new Date(createdAt).toISOString(),
    $updatedAt: new Date(createdAt).toISOString(),
    userId: user,
    provider: "email",
    factors: ["password"],
    ip: "127.0.0.1",
    countryCode: "--",
    expire: new Date(expiresAt).toISOString(),
  });
  await db
    .prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session) " +
        "VALUES(?,?,?,?,?,?,?,?,0)",
    )
    .bind(project, user, id, sha256(secret), createdAt, expiresAt, factors, model)
    .run();
  return credential(user, secret);
}

async function addKey(project, secret, id) {
  await db
    .prepare(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,sealed_secret,ephemeral) " +
        "VALUES(?,?,?,NULL,?,?,NULL,0)",
    )
    .bind(project, sha256(secret), JSON.stringify(["users.write"]), id, JSON.stringify({ $id: id, name: id }))
    .run();
}

function mintClaims(project, user, session, overrides = {}) {
  const now = Math.floor(Date.now() / 1000);
  return {
    projectId: project,
    userId: user,
    sessionId: session,
    exp: now + 900,
    ...overrides,
  };
}

async function seed() {
  for (const project of [projectA, projectB]) {
    await db.prepare("INSERT INTO platform_projects(id) VALUES(?1)").bind(project).run();
    await db
      .prepare(
        "UPDATE platform_projects SET project_metadata=?2 WHERE id=?1",
      )
      .bind(project, JSON.stringify(project === projectA ? { teamId: "jwt-proof-team" } : {}))
      .run();
  }
  await addUser(projectA, "jwt-user");
  await addUser(projectA, "jwt-blocked", { enabled: false });
  await addUser(projectA, "jwt-reset", { reset: true });
  await addUser(projectA, "jwt-mfa", { minimumFactors: 2 });
  await addUser(projectB, "jwt-user", { email: "other-jwt-user@example.test" });

  await addSession(projectA, "jwt-user", { id: "jwt-session", secret: "jwt-session-secret" });
  await addSession(projectB, "jwt-user", { id: "jwt-foreign-session", secret: "jwt-foreign-session-secret" });
  await addSession(projectA, "jwt-mfa", { id: "jwt-mfa-session", secret: "jwt-mfa-secret", factors: 1 });

  await addKey(projectA, keyA, "jwt-proof-key-a");
  await addKey(projectB, keyB, "jwt-proof-key-b");

  // An operator console session with an owner membership on project A, for the
  // reference's `auth: [ADMIN, KEY]` authorization of the users JWT route.
  const operator = profile("jwt-operator", { email: "jwt-operator@example.test" });
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,
        membership_roles,email) VALUES('console','jwt-operator',1,0,1,'{}',?1,'[]','jwt-operator@example.test')",
    )
    .bind(JSON.stringify(operator))
    .run();
  const operatorCredential = await addSession(consoleProject, "jwt-operator", {
    id: "jwt-operator-session",
    secret: "jwt-operator-secret",
  });
  await db
    .prepare(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console','jwt-proof-team','proof team',?1,?1)",
    )
    .bind(stamp)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) " +
        "VALUES('console','jwt-proof-membership','jwt-proof-team','jwt-operator','[\"owner\"]',1,?1,?1,?1)",
    )
    .bind(stamp)
    .run();
  return { operatorCredential };
}

try {
  await start();
  await migrate(db, migrations);
  const { operatorCredential } = await seed();

  // ---------------------------------------------------------------------------
  // Platform JWT: reference claim shape and successful use
  // ---------------------------------------------------------------------------
  const sessionCredential = credential("jwt-user", "jwt-session-secret");
  const minted = await request("POST", "/v1/account/jwts", { session: sessionCredential, body: {} });
  assert.equal(minted.status, 201, minted.text);
  const jwt = minted.json.jwt;
  assert.equal(typeof jwt, "string");
  assert.equal(minted.text.includes("secret"), false, "the mint response carries no session secret");
  assert.match(minted.headers.get("cache-control") ?? "", /private/);
  assert.match(minted.headers.get("cache-control") ?? "", /no-store/);

  const decoded = decodeJwt(jwt);
  assert.deepEqual(Object.keys(decoded.header).sort(), ["alg", "typ"]);
  assert.equal(decoded.header.alg, "HS256");
  assert.equal(decoded.header.typ, "JWT");
  assert.equal(decoded.header.kid, undefined, "the reference mints no kid");
  assert.deepEqual(Object.keys(decoded.payload).sort(), ["exp", "projectId", "sessionId", "userId"]);
  assert.equal(decoded.payload.projectId, projectA);
  assert.equal(decoded.payload.userId, "jwt-user");
  assert.equal(decoded.payload.sessionId, "jwt-session");
  const lifetime = decoded.payload.exp - Math.floor(Date.now() / 1000);
  assert.ok(lifetime > 850 && lifetime <= 900, `default duration is 900s, got ${lifetime}`);
  assert.ok(signedBy(jwt, instanceKeyV1), "the token is signed with the current instance key");

  const account = await request("GET", "/v1/account", { jwt });
  assert.equal(account.status, 200, account.text);
  assert.equal(account.json.$id, "jwt-user");
  assert.match(account.headers.get("cache-control") ?? "", /private/);
  assert.match(account.headers.get("cache-control") ?? "", /no-store/);
  passed("platform_jwt_mint_and_verify");

  // The session header is an equal credential to the cookie.
  const headerMinted = await request("POST", "/v1/account/jwts", { session: sessionCredential, body: { duration: 60 } });
  assert.equal(headerMinted.status, 201, headerMinted.text);
  const headerToken = headerMinted.json.jwt;
  assert.equal((await request("GET", "/v1/account", { jwt: headerToken })).status, 200);
  assert.equal((await request("GET", "/v1/account", { session: sessionCredential })).status, 200);
  passed("x_appwrite_session_header_mints_and_authenticates");

  // ---------------------------------------------------------------------------
  // Double authentication and JWT chaining are refused
  // ---------------------------------------------------------------------------
  expectError(
    await request("GET", "/v1/account", { jwt, headers: { cookie: sessionCookie(projectA, sessionCredential) } }),
    403,
    "user_jwt_and_cookie_set",
    "jwt_and_cookie",
  );
  expectError(
    await request("GET", "/v1/account", { jwt, session: sessionCredential }),
    403,
    "user_jwt_and_cookie_set",
    "jwt_and_session_header",
  );
  expectError(
    await request("POST", "/v1/account/jwts", { jwt, body: {} }),
    403,
    "user_jwt_creation_denied",
    "account_jwt_cannot_mint",
  );
  expectError(
    await request("POST", "/v1/users/jwt-user/jwts", { key: keyA, jwt, body: {} }),
    403,
    "user_jwt_creation_denied",
    "users_jwt_cannot_mint",
  );
  passed("jwt_cannot_chain_or_combine_with_a_session");

  // ---------------------------------------------------------------------------
  // Expiry, nbf, iat and signature matrix
  // ---------------------------------------------------------------------------
  const now = Math.floor(Date.now() / 1000);
  const valid = (overrides) => signJwt(mintClaims(projectA, "jwt-user", "jwt-session", overrides), instanceKeyV1);

  expectError(await request("GET", "/v1/account", { jwt: valid({ exp: now - 1 }) }), 401, "user_jwt_invalid", "expired");
  expectError(
    await request("GET", "/v1/account", { jwt: valid({ exp: now + 7200, iat: now - 7200 }) }),
    401,
    "user_jwt_invalid",
    "iat_older_than_one_hour",
  );
  expectError(await request("GET", "/v1/account", { jwt: valid({ iat: now + 120 }) }), 401, "user_jwt_invalid", "iat_future");
  expectError(await request("GET", "/v1/account", { jwt: valid({ nbf: now + 120 }) }), 401, "user_jwt_invalid", "nbf_future");
  assert.equal((await request("GET", "/v1/account", { jwt: valid({ nbf: now - 1 }) })).status, 200, "nbf in the past");
  assert.equal(
    (await request("GET", "/v1/account", { jwt: valid({ exp: now + 7200 }) })).status,
    401,
    "an exp beyond the one-hour ceiling is capped without iat",
  );

  expectError(
    await request("GET", "/v1/account", { jwt: signJwt(mintClaims(projectA, "jwt-user", "jwt-session"), "wrong-key") }),
    401,
    "user_jwt_invalid",
    "wrong_key",
  );
  const tampered = decodeJwt(valid({}));
  tampered.payload.userId = "jwt-reset";
  const tamperedToken = `${Buffer.from(JSON.stringify(tampered.header)).toString("base64url")}.${Buffer.from(
    JSON.stringify(tampered.payload),
  ).toString("base64url")}.${tampered.signature}`;
  expectError(await request("GET", "/v1/account", { jwt: tamperedToken }), 401, "user_jwt_invalid", "tampered_payload");
  expectError(
    await request("GET", "/v1/account", { jwt: signJwt(mintClaims(projectA, "jwt-user", "jwt-session"), instanceKeyV1, { typ: "JWT", alg: "none" }) }),
    401,
    "user_jwt_invalid",
    "alg_none",
  );
  expectError(
    await request("GET", "/v1/account", { jwt: signJwt(mintClaims(projectA, "jwt-user", "jwt-session"), instanceKeyV1, { typ: "JWT", alg: "RS256" }) }),
    401,
    "user_jwt_invalid",
    "alg_rs256",
  );
  expectError(
    await request("GET", "/v1/account", {
      jwt: signJwt(mintClaims(projectA, "jwt-user", "jwt-session"), instanceKeyV1, { typ: "JWT", alg: "HS256", kid: "v1" }),
    }),
    401,
    "user_jwt_invalid",
    "kid_unknown",
  );
  expectError(await request("GET", "/v1/account", { jwt: `${jwt}.extra` }), 401, "user_jwt_invalid", "four_segments");
  passed("expiry_nbf_iat_and_signature_matrix");

  // ---------------------------------------------------------------------------
  // Project, user and session binding
  // ---------------------------------------------------------------------------
  expectError(
    await request("GET", "/v1/account", { jwt: valid({ projectId: projectB }) }),
    401,
    "general_unauthorized_scope",
    "foreign_project_bound_token_is_a_guest",
  );
  const legacy = signJwt({ userId: "jwt-user", sessionId: "jwt-session", iat: now, exp: now + 3600 }, instanceKeyV1);
  assert.equal((await request("GET", "/v1/account", { jwt: legacy })).status, 200, "legacy token in the owner project");
  expectError(
    await request("GET", "/v1/account", { project: projectB, jwt: legacy }),
    401,
    "general_unauthorized_scope",
    "legacy_token_in_another_project",
  );
  expectError(
    await request("GET", "/v1/account", { jwt: signJwt({ userId: "jwt-user", iat: now, exp: now + 3600 }, instanceKeyV1) }),
    401,
    "general_unauthorized_scope",
    "legacy_sessionless_is_unbound",
  );
  const sessionless = await request("POST", "/v1/users/jwt-user/jwts", { key: keyA, body: {} });
  assert.equal(sessionless.status, 201, sessionless.text);
  assert.equal(decodeJwt(sessionless.json.jwt).payload.sessionId, "", "no session row means a sessionless token");
  assert.equal((await request("GET", "/v1/account", { jwt: sessionless.json.jwt })).status, 200);
  const recent = await request("POST", "/v1/users/jwt-user/jwts", { key: keyA, body: { sessionId: "recent()" } });
  assert.equal(recent.status, 201, recent.text);
  assert.equal(decodeJwt(recent.json.jwt).payload.sessionId, "jwt-session", "recent() selects the newest session");
  expectError(
    await request("GET", "/v1/account", { jwt: valid({ userId: "missing-user" }) }),
    401,
    "general_unauthorized_scope",
    "unknown_user",
  );
  expectError(
    await request("GET", "/v1/account", { jwt: valid({ sessionId: "jwt-foreign-session" }) }),
    401,
    "general_unauthorized_scope",
    "session_of_another_project",
  );
  passed("project_user_and_session_binding");

  // A session id held by two projects becomes permanently ambiguous, including
  // for a project-bound token and after the duplicate row is deleted.
  await addSession(projectA, "jwt-user", { id: "jwt-shared", secret: "jwt-shared-a" });
  await addSession(projectB, "jwt-user", { id: "jwt-shared", secret: "jwt-shared-b" });
  const owner = await db.prepare("SELECT project_id, ambiguous FROM platform_jwt_session_owners WHERE session_id=?").bind("jwt-shared").first();
  assert.equal(owner.ambiguous, 1, "the owner row records the ambiguity");
  const ambiguousBound = valid({ sessionId: "jwt-shared" });
  const ambiguousLegacy = signJwt({ userId: "jwt-user", sessionId: "jwt-shared", iat: now, exp: now + 3600 }, instanceKeyV1);
  expectError(await request("GET", "/v1/account", { jwt: ambiguousBound }), 401, "general_unauthorized_scope", "ambiguous_bound");
  expectError(await request("GET", "/v1/account", { jwt: ambiguousLegacy }), 401, "general_unauthorized_scope", "ambiguous_legacy");
  await db.prepare("DELETE FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?").bind(projectB, "jwt-user", "jwt-shared").run();
  expectError(await request("GET", "/v1/account", { jwt: ambiguousBound }), 401, "general_unauthorized_scope", "ambiguous_bound_after_delete");
  expectError(await request("GET", "/v1/account", { jwt: ambiguousLegacy }), 401, "general_unauthorized_scope", "ambiguous_legacy_after_delete");
  passed("ambiguous_session_owner_stays_refused");

  // ---------------------------------------------------------------------------
  // Claims are not authorization: iss/aud/scopes/roles grant nothing
  // ---------------------------------------------------------------------------
  const decorated = valid({
    iss: "https://issuer.example.test",
    aud: "some-other-audience",
    scopes: ["users.write", "keys.write"],
    roles: ["admin", "owner"],
  });
  assert.equal((await request("GET", "/v1/account", { jwt: decorated })).status, 200, "unknown claims are ignored");
  expectError(await request("GET", "/v1/users", { jwt: decorated }), 401, "general_unauthorized_scope", "scopes_claim_does_not_grant");
  expectError(
    await request("GET", "/v1/account", { jwt: valid({ projectId: projectB, aud: projectA, iss: projectA }) }),
    401,
    "general_unauthorized_scope",
    "issuer_audience_do_not_grant_a_project",
  );
  passed("issuer_audience_scope_and_role_claims_grant_nothing");

  // ---------------------------------------------------------------------------
  // Blocked, reset, MFA and account-state checks
  // ---------------------------------------------------------------------------
  const blockedToken = await request("POST", "/v1/users/jwt-blocked/jwts", { key: keyA, body: {} });
  assert.equal(blockedToken.status, 201, blockedToken.text);
  expectError(await request("GET", "/v1/account", { jwt: blockedToken.json.jwt }), 403, "user_blocked", "blocked_user");
  const resetToken = await request("POST", "/v1/users/jwt-reset/jwts", { key: keyA, body: {} });
  assert.equal(resetToken.status, 201, resetToken.text);
  expectError(
    await request("GET", "/v1/account", { jwt: resetToken.json.jwt }),
    412,
    "user_password_reset_required",
    "password_reset_required",
  );
  const mfaToken = await request("POST", "/v1/users/jwt-mfa/jwts", {
    key: keyA,
    body: { sessionId: "jwt-mfa-session" },
  });
  assert.equal(mfaToken.status, 201, mfaToken.text);
  expectError(await request("GET", "/v1/account", { jwt: mfaToken.json.jwt }), 401, "user_more_factors_required", "mfa_factor");
  await db.prepare("UPDATE platform_sessions SET factors=2 WHERE project_id=? AND id=?").bind(projectA, "jwt-mfa-session").run();
  assert.equal((await request("GET", "/v1/account", { jwt: mfaToken.json.jwt })).status, 200, "MFA factor satisfied");
  passed("account_state_checks_cover_jwt_requests");

  // ---------------------------------------------------------------------------
  // Revocation on session and user delete
  // ---------------------------------------------------------------------------
  const revocationToken = (await request("POST", "/v1/account/jwts", { session: sessionCredential, body: { duration: 3600 } })).json.jwt;
  await db.prepare("DELETE FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?").bind(projectA, "jwt-user", "jwt-session").run();
  expectError(await request("GET", "/v1/account", { jwt: revocationToken }), 401, "general_unauthorized_scope", "deleted_session");
  expectError(await request("GET", "/v1/account", { jwt }), 401, "general_unauthorized_scope", "old_session_token");
  assert.equal(
    (await request("GET", "/v1/account", { jwt: sessionless.json.jwt })).status,
    200,
    "a sessionless token has no session to revoke",
  );
  await db.prepare("DELETE FROM platform_users WHERE project_id=? AND id=?").bind(projectA, "jwt-user").run();
  expectError(await request("GET", "/v1/account", { jwt: sessionless.json.jwt }), 401, "general_unauthorized_scope", "deleted_user");
  // Recreating the same user id must not revive a token bound to the deleted
  // session, even though it does revive a sessionless token (reference residual).
  await addUser(projectA, "jwt-user");
  expectError(await request("GET", "/v1/account", { jwt: revocationToken }), 401, "general_unauthorized_scope", "recreated_user_bound");
  assert.equal((await request("GET", "/v1/account", { jwt: sessionless.json.jwt })).status, 200, "sessionless residual is documented");
  passed("revocation_on_session_and_user_delete");

  // ---------------------------------------------------------------------------
  // Admin-session minting on the users JWT route (`auth: [ADMIN, KEY]`)
  // ---------------------------------------------------------------------------
  const admin = { mode: "admin", headers: { cookie: sessionCookie(consoleProject, operatorCredential) } };
  const adminMint = await request("POST", "/v1/users/jwt-user/jwts", { ...admin, body: { duration: 300 } });
  assert.equal(adminMint.status, 201, adminMint.text);
  const adminClaims = decodeJwt(adminMint.json.jwt).payload;
  assert.equal(adminClaims.projectId, projectA);
  assert.equal((await request("GET", "/v1/account", { jwt: adminMint.json.jwt })).status, 200);
  expectError(
    await request("POST", "/v1/users/jwt-user/jwts", { ...admin, jwt: adminMint.json.jwt, body: {} }),
    403,
    "user_jwt_creation_denied",
    "admin_request_with_jwt_cannot_mint",
  );
  passed("admin_session_mints_user_jwt");

  // ---------------------------------------------------------------------------
  // Project policy disables minting, not already-issued tokens (reference)
  // ---------------------------------------------------------------------------
  await db.prepare("UPDATE platform_projects SET auth_policy='{\"JWT\":false}' WHERE id=?").bind(projectA).run();
  expectError(
    await request("POST", "/v1/account/jwts", { session: credential("jwt-user", "jwt-session-secret"), body: {} }),
    501,
    "user_auth_method_unsupported",
    "jwt_policy_disabled",
  );
  await db.prepare("UPDATE platform_projects SET auth_policy='{}' WHERE id=?").bind(projectA).run();
  passed("project_jwt_policy_gates_minting");

  // ---------------------------------------------------------------------------
  // Key rotation: CURRENT/OLDEST semantics and the placeholder refusal
  // ---------------------------------------------------------------------------
  // Add a live session again for minting after the deletion scenarios.
  const rotatedCredential = await addSession(projectA, "jwt-user", { id: "jwt-rotated", secret: "jwt-rotated-secret" });
  await db
    .prepare(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,sealed_secret,ephemeral) " +
        "VALUES(?1,?2,?3,NULL,'jwt-proof-key-a-2',?4,NULL,0)",
    )
    .bind(projectA, sha256(keyA), JSON.stringify(["users.write"]), JSON.stringify({ $id: "jwt-proof-key-a-2" }))
    .run()
    .catch(() => {});

  const v1Token = (await request("POST", "/v1/account/jwts", { session: rotatedCredential, body: {} })).json.jwt;
  assert.ok(signedBy(v1Token, instanceKeyV1));

  await stop();
  await start({ _APP_OPENSSL_KEY_V2: instanceKeyV2, _APP_OPENSSL_KEY_CURRENT: "2", _APP_OPENSSL_KEY_OLDEST: "1" });
  assert.equal((await request("GET", "/v1/account", { jwt: v1Token })).status, 200, "V1 remains accepted while OLDEST=1");
  const v2Token = (await request("POST", "/v1/account/jwts", { session: rotatedCredential, body: {} })).json.jwt;
  assert.ok(signedBy(v2Token, instanceKeyV2), "new tokens sign with V2");
  assert.equal(signedBy(v2Token, instanceKeyV1), false);
  passed("rotation_signs_with_current_and_accepts_old");

  await stop();
  await start({ _APP_OPENSSL_KEY_V2: instanceKeyV2, _APP_OPENSSL_KEY_CURRENT: "2", _APP_OPENSSL_KEY_OLDEST: "2" });
  expectError(await request("GET", "/v1/account", { jwt: v1Token }), 401, "user_jwt_invalid", "oldest_retires_v1");
  assert.equal((await request("GET", "/v1/account", { jwt: v2Token })).status, 200, "V2 still accepted");
  passed("rotation_oldest_retires_an_old_key");

  await stop();
  await start({ _APP_OPENSSL_KEY_V1: "your-secret-key", _APP_OPENSSL_KEY_CURRENT: "1" });
  const placeholder = await request("POST", "/v1/account/jwts", { session: rotatedCredential, body: {} });
  assert.equal(placeholder.status, 500, placeholder.text);
  assert.equal(placeholder.json.type, "general_server_error");
  expectError(
    await request("GET", "/v1/account", { jwt: signJwt(mintClaims(projectA, "jwt-user", "jwt-rotated"), "your-secret-key") }),
    401,
    "user_jwt_invalid",
    "placeholder_token",
  );
  passed("placeholder_key_is_rejected");

  // ---------------------------------------------------------------------------
  // JWKS: reference shape, kid selection, public-only, rotation and gating
  // ---------------------------------------------------------------------------
  await stop();
  const signingA = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const privateA = signingA.privateKey.export({ format: "jwk" });
  await start({ _APP_MOCK_OIDC_PRIVATE_JWK: JSON.stringify(privateA) });

  const jwksResponse = await request("GET", "/v1/mock/tests/general/oauth2/jwks", { project: null });
  assert.equal(jwksResponse.status, 200, jwksResponse.text);
  assert.match(jwksResponse.headers.get("cache-control") ?? "", /private/);
  assert.match(jwksResponse.headers.get("cache-control") ?? "", /no-store/);
  assert.equal(Array.isArray(jwksResponse.json.keys), true);
  assert.equal(jwksResponse.json.keys.length, 1);
  const jwk = jwksResponse.json.keys[0];
  assert.deepEqual(Object.keys(jwk).sort(), ["alg", "e", "kid", "kty", "n", "use"], "the JWKS exposes public members only");
  assert.equal(jwk.kty, "RSA");
  assert.equal(jwk.use, "sig");
  assert.equal(jwk.alg, "RS256");
  assert.equal(jwk.e, "AQAB");
  const expectedKid = createHash("sha1").update(Buffer.from(jwk.n, "base64url")).digest("hex").slice(0, 16);
  assert.equal(jwk.kid, expectedKid, "kid is the SHA-1 prefix of the modulus");
  assert.equal(jwk.d, undefined);
  assert.equal(jwk.p, undefined);
  assert.equal(jwk.q, undefined);
  assert.equal(jwk.dp, undefined);
  assert.equal(jwk.dq, undefined);
  assert.equal(jwk.qi, undefined);

  const claims = {
    iss: "https://localhost/v1/mock",
    aud: "jwt-jwks-proof-client",
    sub: "jwt-jwks-proof-subject",
    email: "jwt-jwks-proof@example.test",
    email_verified: true,
    iat: now,
    exp: now + 600,
  };
  const idToken = await request(
    "GET",
    `/v1/mock/tests/general/oauth2/id-token?claims=${encodeURIComponent(JSON.stringify(claims))}`,
    { project: null },
  );
  assert.equal(idToken.status, 200, idToken.text);
  const idDecoded = decodeJwt(idToken.json.token);
  assert.equal(idDecoded.header.alg, "RS256");
  assert.equal(idDecoded.header.kid, jwk.kid, "the token selects the advertised kid");
  const publicKeyA = createPublicKey({ key: { kty: "RSA", n: jwk.n, e: jwk.e }, format: "jwk" });
  const verifiedA = verifySignature(
    "RSA-SHA256",
    Buffer.from(idDecoded.signingInput),
    publicKeyA,
    Buffer.from(idDecoded.signature, "base64url"),
  );
  assert.equal(verifiedA, true, "the JWKS is sufficient to verify the ID token");
  passed("jwks_shape_public_members_and_kid_selection");

  // The mock is a development fixture; the same route on a public host is not
  // an exposed key set.
  const publicHost = await request("GET", "/v1/mock/tests/general/oauth2/jwks", {
    project: null,
    host: "jwt-jwks-proof.example.test",
  });
  assert.equal(publicHost.status, 404, "the mock JWKS is loopback/development only");

  // Rotate the signing key and prove the old kid is gone rather than cached by
  // the mock route.
  await stop();
  const signingB = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const privateB = signingB.privateKey.export({ format: "jwk" });
  await start({ _APP_MOCK_OIDC_PRIVATE_JWK: JSON.stringify(privateB) });
  const rotatedJwks = await request("GET", "/v1/mock/tests/general/oauth2/jwks", { project: null });
  assert.equal(rotatedJwks.status, 200, rotatedJwks.text);
  const rotatedJwk = rotatedJwks.json.keys[0];
  assert.notEqual(rotatedJwk.kid, jwk.kid, "the rotated key advertises a new kid");
  const publicKeyB = createPublicKey({ key: { kty: "RSA", n: rotatedJwk.n, e: rotatedJwk.e }, format: "jwk" });
  assert.equal(
    verifySignature("RSA-SHA256", Buffer.from(idDecoded.signingInput), publicKeyB, Buffer.from(idDecoded.signature, "base64url")),
    false,
    "a token signed by the retired key does not verify under the rotated JWKS",
  );
  const rotatedToken = await request(
    "GET",
    `/v1/mock/tests/general/oauth2/id-token?claims=${encodeURIComponent(JSON.stringify(claims))}`,
    { project: null },
  );
  const rotatedDecoded = decodeJwt(rotatedToken.json.token);
  assert.equal(rotatedDecoded.header.kid, rotatedJwk.kid);
  assert.equal(
    verifySignature(
      "RSA-SHA256",
      Buffer.from(rotatedDecoded.signingInput),
      publicKeyB,
      Buffer.from(rotatedDecoded.signature, "base64url"),
    ),
    true,
    "the rotated key signs a token verified by its own JWKS",
  );
  passed("jwks_key_rotation_and_isolation");

  // Platform JWTs are symmetric: no route publishes their key, and the mock's
  // RSA JWKS cannot verify them.
  const platformKeySet = await request("GET", "/.well-known/jwks.json", { project: null });
  assert.equal(platformKeySet.status, 404, "platform JWTs have no published key set");
  assert.equal(
    verifySignature(
      "RSA-SHA256",
      Buffer.from(decodeJwt(v2Token).signingInput),
      publicKeyB,
      Buffer.from(decodeJwt(v2Token).signature, "base64url"),
    ),
    false,
    "the OIDC JWKS cannot verify a platform HS256 token",
  );
  passed("platform_jwt_is_not_published_on_a_jwks");

  process.stdout.write(
    JSON.stringify({
      suite: "jwt-jwks-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await stop();
}