// Mock service proof.
//
// Drives the built Worker over Miniflare to cover the two reference surfaces
// the mock service owns:
//
//   * `worker/src/mock.rs` — the development fixtures that are not OAuth2/OIDC
//     provider stand-ins: the unprefixed key, the GitHub installation callback,
//     the locale probe and the malformed avatar fixtures;
//   * `worker/src/project/mocks.rs` — mock phone create/list/get/update/delete,
//     scopes, project isolation, the `auth/mock-numbers` replacement route and
//     the OTP codes those numbers feed into the account phone flows.
//
// It also proves that every development-only route stays unreachable in a
// production profile, including when `_APP_MOCK_OIDC_PRIVATE_JWK` is present,
// and captures the message a mock messaging provider emits.
//
// Build the Worker first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
// Then run with a fresh persistence directory:
//
//   node crates/fullboard/migration/fixtures/mock-service-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-mock-service-state
//
// The proof seeds two projects and their keys itself; it boots the bundle once
// as production (with the OIDC mock secret present), once as development
// without that secret and once as development with it.

import assert from "node:assert/strict";
import { createHash, generateKeyPairSync } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node mock-service-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const projectA = "mock-service-a";
const projectB = "mock-service-b";
const fullKeyA = "standard_mock_service_a_full";
const readKeyA = "standard_mock_service_a_read";
const writeKeyA = "standard_mock_service_a_write";
const fullKeyB = "standard_mock_service_b_full";
const mockKeySecret = "synthetic-mock-service-key";
const stamp = "2026-01-01T00:00:00.000Z";
const scenarios = [];
const outbound = [];
const passed = (scenario) => {
  scenarios.push({ id: "mock-service-proof:" + scenario, status: "passed" });
  console.log("ok mock-service-proof:" + scenario);
};

const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const privateJwk = privateKey.export({ format: "jwk" });

// The scopes the seeded keys hold. `mocks.read`/`mocks.write` are the two names
// the mock phone routes declare; the rest let the proof reach account, project,
// messaging and provider routes through the same key.
const fullScopes = [
  "mocks.read",
  "mocks.write",
  "keys.read",
  "keys.write",
  "project.read",
  "project.write",
  "projects.read",
  "projects.write",
  "sessions.write",
  "users.read",
  "users.write",
  "messages.read",
  "messages.write",
  "providers.read",
  "providers.write",
];

function options(environment, { oidc = false, providerTest = false } = {}) {
  const bindings = {
    APP_LOCALE: "en",
    APP_STORAGE_ANTIVIRUS: "disabled",
    _APP_ENV: environment,
    _APP_OPENSSL_KEY_CURRENT: "1",
    _APP_OPENSSL_KEY_V1: "synthetic-mock-service-proof-key",
    _APP_OPTIONS_ABUSE: "disabled",
    _APP_SMS_PROVIDER: "mock",
  };
  if (oidc) {
    bindings._APP_MOCK_OIDC_PRIVATE_JWK = JSON.stringify(privateJwk);
  }
  if (providerTest) {
    bindings._APP_MESSAGING_PROVIDER_TEST = "enabled";
  }
  return convertV4MiniflareOptions({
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
    queueProducers: { EVENTS: "mock-service-events" },
    queueConsumers: { "mock-service-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings,
    async outboundService(request) {
      const body = request.method === "GET" ? "" : await request.text();
      outbound.push({
        url: request.url,
        method: request.method,
        headers: Object.fromEntries(request.headers.entries()),
        body,
      });
      return Response.json({ accepted: true });
    },
  });
}

// D1's `exec()` runs one statement batch per line, so a multi-line statement is
// rejected. Strip SQL comments and fold the file onto one line; SQLite then
// executes every semicolon-separated statement, including trigger bodies.
function foldSql(sql) {
  let folded = "";
  let quote = "";
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote) {
      folded += character;
      if (character === quote) {
        if (sql[index + 1] === quote) {
          folded += sql[index + 1];
          index += 1;
        } else {
          quote = "";
        }
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      folded += character;
      continue;
    }
    if (character === "-" && sql[index + 1] === "-") {
      while (index < sql.length && sql[index] !== "\n") {
        index += 1;
      }
      folded += " ";
      continue;
    }
    folded += character === "\n" || character === "\r" ? " " : character;
  }
  return folded;
}

async function migrate(db) {
  const migrations = resolve(here, "../../worker/migrations");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    await db.exec(foldSql(readFileSync(resolve(migrations, file), "utf8")));
  }
}

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const basePolicy = () => ({ limit: 0, maxSessions: 10, duration: 31_536_000, mockNumbers: [] });

function accountProfile(id, { phone = "", phoneVerification = false, targets = [] } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    registration: stamp,
    status: true,
    labels: [],
    passwordUpdate: "",
    email: "",
    phone,
    emailVerification: false,
    phoneVerification,
    mfa: false,
    prefs: {},
    targets,
    accessedAt: stamp,
    impersonator: false,
    impersonatorUserId: null,
  };
}

function keyProfile(id, name, scopes) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name,
    expire: "",
    description: "",
    accessedAt: "",
    sdks: [],
    scopes,
  };
}

function sessionJson(id, userId, secret) {
  const created = Date.now();
  return {
    created,
    expires: created + 86_400_000,
    id,
    secret,
    response: {
      $id: id,
      $createdAt: new Date(created).toISOString(),
      $updatedAt: new Date(created).toISOString(),
      userId,
      provider: "email",
      factors: ["password"],
      ip: "127.0.0.1",
      countryCode: "--",
      expire: new Date(created + 86_400_000).toISOString(),
    },
  };
}

function sessionCookie(project, userId, secret, sessionId) {
  const encoded = Buffer.from(JSON.stringify({ id: userId, secret, sessionId })).toString("base64");
  return "a_session_" + project + "=" + encodeURIComponent(encoded);
}

async function seed(db) {
  const statements = [
    db
      .prepare("INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata) VALUES(?,?,?,?)")
      .bind(projectA, "Mock Service A", JSON.stringify(basePolicy()), JSON.stringify({ teamId: "team-a" })),
    db
      .prepare("INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata) VALUES(?,?,?,?)")
      .bind(projectB, "Mock Service B", JSON.stringify(basePolicy()), JSON.stringify({ teamId: "team-b" })),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret,ephemeral) VALUES(?,?,?,?,NULL,?,NULL,0)",
      )
      .bind(projectA, "key-full-a", sha256(fullKeyA), JSON.stringify(fullScopes), JSON.stringify(keyProfile("key-full-a", "Full A", fullScopes))),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret,ephemeral) VALUES(?,?,?,?,NULL,?,NULL,0)",
      )
      .bind(projectA, "key-read-a", sha256(readKeyA), JSON.stringify(["mocks.read"]), JSON.stringify(keyProfile("key-read-a", "Read A", ["mocks.read"]))),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret,ephemeral) VALUES(?,?,?,?,NULL,?,NULL,0)",
      )
      .bind(projectA, "key-write-a", sha256(writeKeyA), JSON.stringify(["mocks.write"]), JSON.stringify(keyProfile("key-write-a", "Write A", ["mocks.write"]))),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret,ephemeral) VALUES(?,?,?,?,NULL,?,NULL,0)",
      )
      .bind(projectB, "key-full-b", sha256(fullKeyB), JSON.stringify(fullScopes), JSON.stringify(keyProfile("key-full-b", "Full B", fullScopes))),
  ];

  // Console identity used by the project control-plane route.
  statements.push(
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,membership_roles,email) VALUES('console',?,1,0,1,'{}',?,'[]',NULL)",
      )
      .bind("console-admin", JSON.stringify(accountProfile("console-admin"))),
    db
      .prepare(
        "INSERT INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES('console','team-a','Team A','{}',?,?)",
      )
      .bind(stamp, stamp),
    db
      .prepare(
        "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console','membership-a','team-a','console-admin','[\"owner\"]',1,?,?,?,?)",
      )
      .bind(stamp, stamp, stamp, stamp),
  );
  const consoleSession = sessionJson("console-session", "console-admin", "console-session-secret");
  statements.push(
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session,device_id,mfa_checked_at_ms) VALUES('console','console-admin',?,?,?,?,1,?,1,NULL,NULL)",
      )
      .bind(
        consoleSession.id,
        sha256(consoleSession.secret),
        consoleSession.created,
        consoleSession.expires,
        JSON.stringify(consoleSession.response),
      ),
  );

  const verifySession = sessionJson("verify-phone-session", "verify-phone-user", "verify-phone-secret");
  statements.push(
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,membership_roles,email) VALUES(?,?,1,0,1,'{}',?,'[]',NULL)",
      )
      .bind(
        projectA,
        "verify-phone-user",
        JSON.stringify(accountProfile("verify-phone-user", { phone: "+12025550112" })),
      ),
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session,device_id,mfa_checked_at_ms) VALUES(?,?,?,?,?,?,1,?,1,NULL,NULL)",
      )
      .bind(
        projectA,
        "verify-phone-user",
        verifySession.id,
        sha256(verifySession.secret),
        verifySession.created,
        verifySession.expires,
        JSON.stringify(verifySession.response),
      ),
  );

  // A development-only mock messaging provider whose endpoint is captured by
  // Miniflare's outboundService, plus one already-recorded message to list.
  statements.push(
    db
      .prepare(
        "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,created_at,updated_at,channel,enabled,options) VALUES(?,?,1,'mock','Mock capture',?,?,'sms',1,?)",
      )
      .bind(projectA, "mock-capture", stamp, stamp, JSON.stringify({ endpoint: "http://127.0.0.1:8787/mock-provider" })),
    db
      .prepare(
        "INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data,topics,users,targets) VALUES(?,?,1,?,?,'sms','sent',?,'[]','[]','[]')",
      )
      .bind(projectA, "captured-sms", stamp, stamp, JSON.stringify({ content: "Your code is 246810" })),
  );

  await db.batch(statements);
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

async function api(runtime, method, path, { project = projectA, key, cookie, json, headers = {}, status } = {}) {
  const values = { ...headers };
  if (project !== null) values["x-appwrite-project"] = project;
  if (key) values["x-appwrite-key"] = key;
  if (cookie) values.cookie = cookie;
  let body;
  if (json !== undefined) {
    values["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
    method,
    headers: values,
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
  if (status !== undefined && response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { status: response.status, headers: response.headers, body: data, text, cookies: cookiesOf(response) };
}

// The OTP inside a phone token's encoded `{id, secret}` client secret.
function tokenOtp(token) {
  return JSON.parse(Buffer.from(token.body.secret, "base64").toString("utf8")).secret;
}

async function bytes(runtime, path, { method = "GET", headers = {} } = {}) {
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, { method, headers, redirect: "manual" });
  return { status: response.status, headers: response.headers, bytes: new Uint8Array(await response.arrayBuffer()) };
}

const text = (value) => Buffer.from(value).toString("utf8");

// ---------------------------------------------------------------------------
// Production profile
// ---------------------------------------------------------------------------

const production = new Miniflare(options("production", { oidc: true }));
try {
  const db = await production.getD1Database("PLATFORM");
  await migrate(db);
  await seed(db);

  const missing = await api(production, "POST", "/v1/mock/api-key-unprefixed", { project: null, json: {}, status: 400 });
  assert.equal(missing.body.message, 'Param "projectId" is not optional.');

  const invalidProject = await api(production, "POST", "/v1/mock/api-key-unprefixed", {
    project: null,
    json: { projectId: "-mock-service-a" },
    status: 400,
  });
  assert.equal(invalidProject.body.type, "general_argument_invalid");
  passed("api_key_validation_precedes_development_gate");

  const gate = await api(production, "POST", "/v1/mock/api-key-unprefixed", {
    project: null,
    json: { projectId: projectA },
    status: 405,
  });
  assert.equal(gate.body.type, "general_not_implemented");
  passed("api_key_requires_development");

  const callbackGate = await api(
    production,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + projectA,
    { project: null, status: 405 },
  );
  assert.equal(callbackGate.body.type, "general_not_implemented");
  passed("github_callback_requires_development");

  for (const [path, label] of [
    ["/v1/mock/tests/general/oauth2", "authorize"],
    ["/v1/mock/tests/general/oauth2/photo", "photo"],
    ["/v1/mock/tests/general/oauth2/jwks", "jwks"],
    ["/v1/mock/tests/general/oauth2/id-token?claims=%7B%22sub%22%3A%22proof%22%7D", "id-token"],
    ["/v1/mock/tests/general/oauth2/oidc/.well-known/openid-configuration", "oidc discovery"],
  ]) {
    const response = await api(production, "GET", path, { project: null, status: 404 });
    assert.equal(response.body.type, "general_route_not_found", label);
  }
  passed("oauth2_oidc_provider_routes_require_development_even_with_the_oidc_secret");

  const providerProbe = await api(production, "POST", "/v1/messaging/providers/mock-capture/test", {
    key: fullKeyA,
    json: { to: "+12025550111", content: "production probe" },
    status: 404,
  });
  assert.equal(providerProbe.body.type, "general_route_not_found");
  passed("mock_provider_probe_requires_development");

  const unauthenticated = await api(production, "GET", "/v1/project/mock-phones", { key: null, status: 401 });
  assert.equal(unauthenticated.body.type, "user_unauthorized");
  passed("mock_phone_routes_require_credentials");

  // The reference leaves the two static fixture routes public in every profile;
  // they serve constants and cannot mutate state.
  const locale = await api(production, "GET", "/v1/mock/tests/locale", { project: null, status: 200 });
  assert.equal(locale.text, "A mock translation for testing purposes.");
  const icon = await bytes(production, "/v1/mock/tests/avatars/bad-icon.png");
  assert.equal(icon.status, 200);
  assert.equal(text(icon.bytes), "<html><body>error page</body></html>");
  const keysBefore = await db.prepare("SELECT count(*) AS total FROM platform_project_keys").first();
  assert.equal(keysBefore.total, 4);
  passed("production_serves_only_static_mock_fixtures");
} finally {
  await production.dispose();
}

// ---------------------------------------------------------------------------
// Development profile without the OIDC signing secret
// ---------------------------------------------------------------------------

const developmentUnsigned = new Miniflare(options("development"));
try {
  const jwks = await api(developmentUnsigned, "GET", "/v1/mock/tests/general/oauth2/jwks", {
    project: null,
    status: 404,
  });
  assert.equal(jwks.body.type, "general_route_not_found");
  const idToken = await api(
    developmentUnsigned,
    "GET",
    "/v1/mock/tests/general/oauth2/id-token?claims=%7B%22sub%22%3A%22proof%22%7D",
    { project: null, status: 404 },
  );
  assert.equal(idToken.body.type, "general_route_not_found");
  passed("oidc_signing_requires_the_mock_jwk");

  const authorize = await api(
    developmentUnsigned,
    "GET",
    "/v1/mock/tests/general/oauth2?client_id=1&redirect_uri=http%3A%2F%2Flocalhost%2Fcallback&scope=email&state=proof-state",
    { project: null, status: 301 },
  );
  const location = new URL(authorize.headers.get("location"));
  assert.equal(location.origin, "http://localhost");
  assert.equal(location.pathname, "/callback");
  assert.equal(location.searchParams.get("code"), "abcdef");
  assert.equal(location.searchParams.get("state"), "proof-state");
  passed("oauth2_authorize_redirects_to_a_loopback_callback");
} finally {
  await developmentUnsigned.dispose();
}

// ---------------------------------------------------------------------------
// Development profile with the OIDC signing secret
// ---------------------------------------------------------------------------

const runtime = new Miniflare(options("development", { oidc: true, providerTest: true }));
try {
  const db = await runtime.getD1Database("PLATFORM");

  // --- OAuth2/OIDC provider fixtures ---------------------------------------

  const jwks = await api(runtime, "GET", "/v1/mock/tests/general/oauth2/jwks", { project: null, status: 200 });
  assert.equal(jwks.headers.get("cache-control"), "private, no-store");
  assert.equal(jwks.body.keys.length, 1);
  assert.equal(jwks.body.keys[0].kty, "RSA");
  assert.equal(jwks.body.keys[0].alg, "RS256");
  assert.match(jwks.body.keys[0].n, /^[A-Za-z0-9_-]+$/);

  const idToken = await api(
    runtime,
    "GET",
    "/v1/mock/tests/general/oauth2/id-token?claims=%7B%22sub%22%3A%22proof%22%7D",
    { project: null, status: 200 },
  );
  const [header, payload] = idToken.body.token.split(".");
  const decodedHeader = JSON.parse(Buffer.from(header, "base64url").toString("utf8"));
  const decodedPayload = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
  assert.equal(decodedHeader.alg, "RS256");
  assert.equal(decodedHeader.typ, "JWT");
  assert.equal(decodedPayload.sub, "proof");

  const oauthToken = await api(
    runtime,
    "GET",
    "/v1/mock/tests/general/oauth2/token?client_id=1&client_secret=123456&grant_type=authorization_code&code=abcdef",
    { project: null, status: 200 },
  );
  assert.equal(oauthToken.body.access_token, "123456");
  assert.equal(oauthToken.body.refresh_token, "tuvwxyz");

  const user = await api(runtime, "GET", "/v1/mock/tests/general/oauth2/user?token=123456", {
    project: null,
    status: 200,
  });
  assert.equal(user.body.email, "useroauth@localhost.test");
  assert.equal(user.body.verified, true);

  const success = await api(runtime, "GET", "/v1/mock/tests/general/oauth2/success", { project: null, status: 200 });
  assert.equal(success.body.result, "success");
  const failure = await api(runtime, "GET", "/v1/mock/tests/general/oauth2/failure", { project: null, status: 400 });
  assert.equal(failure.body.result, "failure");
  const photo = await bytes(runtime, "/v1/mock/tests/general/oauth2/photo");
  assert.equal(photo.status, 200);
  assert.equal(photo.headers.get("content-type"), "image/png");
  passed("oauth2_and_oidc_provider_fixtures");

  // --- API key without the standard prefix ---------------------------------

  const created = await api(runtime, "POST", "/v1/mock/api-key-unprefixed", {
    project: null,
    json: { projectId: projectA },
    status: 201,
  });
  assert.equal(created.headers.get("content-type"), "application/json; charset=UTF-8");
  const mockKey = created.body;
  assert.match(mockKey.$id, /^[0-9a-f]{20}$/);
  assert.equal(mockKey.name, "Outdated key");
  assert.equal(mockKey.secret.length, 256);
  assert.ok(!mockKey.secret.startsWith("standard_"));
  assert.ok(mockKey.scopes.includes("mocks.read"));
  assert.ok(mockKey.scopes.includes("mocks.write"));

  const authenticated = await api(runtime, "GET", "/v1/project", { project: projectA, key: mockKey.secret, status: 200 });
  assert.equal(authenticated.body.$id, projectA);
  const isolatedKey = await api(runtime, "GET", "/v1/project", { project: projectB, key: mockKey.secret, status: 401 });
  assert.equal(isolatedKey.body.type, "user_unauthorized");
  passed("api_key_created_unprefixed_and_project_scoped");

  // --- GitHub installation callback ---------------------------------------

  const callback = await api(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + projectA,
    { project: null, status: 200 },
  );
  assert.match(callback.body.installationId, /^[0-9a-f]{20}$/);
  for (const table of ["platform_vcs_installations", "platform_review_installations"]) {
    const row = await db
      .prepare(`SELECT provider,provider_installation_id FROM ${table} WHERE project_id=? AND id=?`)
      .bind(projectA, callback.body.installationId)
      .first();
    assert.equal(row.provider, "github");
    assert.equal(row.provider_installation_id, "42954928");
  }
  const repeated = await api(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + projectA,
    { project: null, status: 200 },
  );
  assert.equal(repeated.body.installationId, callback.body.installationId);
  const otherProject = await api(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + projectB,
    { project: null, status: 200 },
  );
  assert.notEqual(otherProject.body.installationId, callback.body.installationId);
  passed("github_callback_creates_project_scoped_installations");

  // --- Locale and malformed avatar fixtures --------------------------------

  const english = await api(runtime, "GET", "/v1/mock/tests/locale", { project: null, status: 200 });
  assert.equal(english.headers.get("content-type"), "text/html");
  assert.equal(english.text, "A mock translation for testing purposes.");
  const german = await api(runtime, "GET", "/v1/mock/tests/locale?locale=de", {
    project: null,
    headers: { "x-appwrite-locale": "fr" },
    status: 200,
  });
  assert.equal(german.text, "Eine Beispielübersetzung für Testzwecke.");
  const fallback = await api(runtime, "GET", "/v1/mock/tests/locale?locale=non-existing", {
    project: null,
    status: 200,
  });
  assert.equal(fallback.text, "A mock translation for testing purposes.");
  passed("locale_translation_and_fallback");

  const badIcon = await bytes(runtime, "/v1/mock/tests/avatars/bad-icon.png");
  assert.equal(badIcon.headers.get("content-type"), "text/html");
  assert.equal(text(badIcon.bytes), "<html><body>error page</body></html>");
  const truncated = await bytes(runtime, "/v1/mock/tests/avatars/truncated-icon.png");
  assert.equal(truncated.headers.get("content-type"), "image/png");
  assert.equal(Buffer.from(truncated.bytes).toString("hex"), "89504e470d0a1a0a0000000d49484452");
  const page = await bytes(runtime, "/v1/mock/tests/avatars/favicon-page");
  assert.equal(text(page.bytes).includes('href="/v1/mock/tests/avatars/bad-icon.png"'), true);
  const missingRoute = await api(runtime, "GET", "/v1/mock/tests/unknown", { project: null, status: 404 });
  assert.equal(missingRoute.body.type, "general_route_not_found");
  const wrongMethod = await api(runtime, "POST", "/v1/mock/tests/locale", { project: null, status: 404 });
  assert.equal(wrongMethod.body.type, "general_route_not_found");
  passed("avatar_fixtures_and_unknown_routes");

  // --- Mock phone CRUD -----------------------------------------------------

  const number = "+12025550111";
  const encoded = encodeURIComponent(number);
  const createdPhone = await api(runtime, "POST", "/v1/project/mock-phones", {
    key: fullKeyA,
    json: { number, otp: "246810" },
    status: 201,
  });
  assert.equal(createdPhone.headers.get("cache-control"), "private, no-store");
  assert.equal(createdPhone.body.number, number);
  assert.equal(createdPhone.body.otp, "246810");
  // Model datetimes leave through `Model::formatDatetime()` (`DateTime::formatTz()`, `Response.php` ~684): `+00:00`.
  assert.match(createdPhone.body.$createdAt, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}\+00:00$/);
  const createdAt = createdPhone.body.$createdAt;

  const getEncoded = await api(runtime, "GET", "/v1/project/mock-phones/" + encoded, {
    key: readKeyA,
    status: 200,
  });
  assert.equal(getEncoded.body.number, number);
  assert.equal(getEncoded.body.otp, "246810");
  const getPlain = await api(runtime, "GET", "/v1/project/mock-phones/" + number, { key: fullKeyA, status: 200 });
  assert.equal(getPlain.body.number, number);

  const updated = await api(runtime, "PUT", "/v1/project/mock-phones/" + encoded, {
    key: writeKeyA,
    json: { otp: "135790" },
    status: 200,
  });
  assert.equal(updated.body.number, number);
  assert.equal(updated.body.otp, "135790");
  assert.equal(updated.body.$createdAt, createdAt);

  const listed = await api(runtime, "GET", "/v1/project/mock-phones", { key: readKeyA, status: 200 });
  assert.equal(listed.body.total, 1);
  assert.equal(listed.body.mockNumbers.length, 1);
  assert.equal(listed.body.mockNumbers[0].number, number);
  assert.equal(listed.body.mockNumbers[0].otp, "135790");

  const duplicate = await api(runtime, "POST", "/v1/project/mock-phones", {
    key: fullKeyA,
    json: { number, otp: "111111" },
    status: 409,
  });
  assert.equal(duplicate.body.type, "mock_number_already_exists");
  passed("mock_phone_create_get_update_list");

  // Input validation and key scopes.
  for (const [payload, label] of [
    [{ otp: "123456" }, "missing number"],
    [{ number: "12025550111", otp: "123456" }, "number without plus"],
    [{ number: "+1234567890987654", otp: "123456" }, "number too long"],
    [{ number: "+12025550119", otp: "123" }, "otp too short"],
    [{ number: "+12025550119", otp: "1234567" }, "otp too long"],
    [{ number: "+12025550119", otp: "abc123" }, "otp non numeric"],
    [{ number: "+12025550119" }, "missing otp"],
  ]) {
    const invalid = await api(runtime, "POST", "/v1/project/mock-phones", {
      key: fullKeyA,
      json: payload,
      status: 400,
    });
    assert.equal(invalid.body.type, "general_argument_invalid", label);
  }

  const missingWriteScope = await api(runtime, "POST", "/v1/project/mock-phones", {
    key: readKeyA,
    json: { number: "+12025550119", otp: "123456" },
    status: 401,
  });
  assert.match(missingWriteScope.body.message, /mocks\.write/);
  const missingReadScope = await api(runtime, "GET", "/v1/project/mock-phones", { key: writeKeyA, status: 401 });
  assert.match(missingReadScope.body.message, /mocks\.read/);
  const noKey = await api(runtime, "GET", "/v1/project/mock-phones", { key: null, status: 401 });
  assert.equal(noKey.body.type, "user_unauthorized");
  passed("mock_phone_validation_and_scopes");

  const missingGet = await api(runtime, "GET", "/v1/project/mock-phones/%2B12025550199", {
    key: fullKeyA,
    status: 404,
  });
  assert.equal(missingGet.body.type, "mock_number_not_found");
  const invalidGet = await api(runtime, "GET", "/v1/project/mock-phones/not-a-phone", {
    key: fullKeyA,
    status: 400,
  });
  assert.equal(invalidGet.body.type, "general_argument_invalid");
  assert.match(invalidGet.body.message, /^Invalid `number` param: Phone number must start with a '\+'/);
  const missingUpdate = await api(runtime, "PUT", "/v1/project/mock-phones/%2B12025550199", {
    key: fullKeyA,
    json: { otp: "123456" },
    status: 404,
  });
  assert.equal(missingUpdate.body.type, "mock_number_not_found");
  const missingDelete = await api(runtime, "DELETE", "/v1/project/mock-phones/%2B12025550199", {
    key: fullKeyA,
    status: 404,
  });
  assert.equal(missingDelete.body.type, "mock_number_not_found");
  passed("mock_phone_not_found_and_invalid_numbers");

  // Outbox/audit events.
  const createEvent = await db
    .prepare(
      "SELECT event,audit_event,audit_resource,payload FROM platform_outbox WHERE project_id=? AND audit_event='project.mock-phone.create' ORDER BY id DESC LIMIT 1",
    )
    .bind(projectA)
    .first();
  assert.equal(createEvent.event, "mock-phones." + number + ".create");
  assert.equal(createEvent.audit_resource, "project.mock-phone/" + number);
  assert.equal(JSON.parse(createEvent.payload).number, number);
  const updateEvent = await db
    .prepare(
      "SELECT event,audit_event FROM platform_outbox WHERE project_id=? AND audit_event='project.mock-phone.update' ORDER BY id DESC LIMIT 1",
    )
    .bind(projectA)
    .first();
  assert.equal(updateEvent.event, "mock-phones." + number + ".update");
  passed("mock_phone_events_are_queued");

  // --- List pagination defaults -------------------------------------------

  const bulk = Array.from({ length: 30 }, (_, index) => ({
    phone: "+1202555" + String(1000 + index),
    otp: "123456",
    $createdAt: stamp,
    $updatedAt: stamp,
  }));
  await db
    .prepare("UPDATE platform_projects SET auth_policy=? WHERE id=?")
    .bind(JSON.stringify({ ...basePolicy(), mockNumbers: bulk }), projectA)
    .run();
  const all = await api(runtime, "GET", "/v1/project/mock-phones", { key: fullKeyA, status: 200 });
  assert.equal(all.body.total, 30);
  assert.equal(all.body.mockNumbers.length, 30, "the reference returns every number without a limit");
  const limited = await api(
    runtime,
    "GET",
    "/v1/project/mock-phones?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [10] })),
    { key: fullKeyA, status: 200 },
  );
  assert.equal(limited.body.total, 30);
  assert.equal(limited.body.mockNumbers.length, 10);
  const offset = await api(
    runtime,
    "GET",
    "/v1/project/mock-phones?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "offset", values: [25] })),
    { key: fullKeyA, status: 200 },
  );
  assert.equal(offset.body.mockNumbers.length, 5);
  const noTotal = await api(runtime, "GET", "/v1/project/mock-phones?total=false", { key: fullKeyA, status: 200 });
  assert.equal(noTotal.body.total, 0);
  assert.equal(noTotal.body.mockNumbers.length, 30);
  const unsupported = await api(
    runtime,
    "GET",
    "/v1/project/mock-phones?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "orderAsc", attribute: "number", values: [] })),
    { key: fullKeyA, status: 400 },
  );
  assert.equal(unsupported.body.type, "general_query_invalid");
  passed("mock_phone_list_defaults_and_pagination");

  // --- Project isolation ---------------------------------------------------

  const otherNumber = "+12025550121";
  const otherCreated = await api(runtime, "POST", "/v1/project/mock-phones", {
    project: projectB,
    key: fullKeyB,
    json: { number: otherNumber, otp: "777777" },
    status: 201,
  });
  assert.equal(otherCreated.body.number, otherNumber);
  const otherList = await api(runtime, "GET", "/v1/project/mock-phones", { project: projectB, key: fullKeyB, status: 200 });
  assert.equal(otherList.body.total, 1);
  assert.equal(otherList.body.mockNumbers[0].number, otherNumber);
  const crossProjectKey = await api(runtime, "GET", "/v1/project/mock-phones", {
    project: projectB,
    key: fullKeyA,
    status: 401,
  });
  assert.equal(crossProjectKey.body.type, "user_unauthorized");
  await db.prepare("UPDATE platform_projects SET auth_policy=? WHERE id=?").bind(JSON.stringify(basePolicy()), projectA).run();
  const afterResetA = await api(runtime, "GET", "/v1/project/mock-phones", { key: fullKeyA, status: 200 });
  assert.equal(afterResetA.body.total, 0);
  const untouchedB = await api(runtime, "GET", "/v1/project/mock-phones", { project: projectB, key: fullKeyB, status: 200 });
  assert.equal(untouchedB.body.total, 1);
  passed("mock_phones_are_project_scoped");

  // --- Control-plane replacement (seed/reset) ------------------------------

  const consoleCookie = sessionCookie("console", "console-admin", "console-session-secret", "console-session");
  const seeded = await api(runtime, "PATCH", "/v1/projects/" + projectA + "/auth/mock-numbers", {
    project: "console",
    cookie: consoleCookie,
    json: {
      numbers: [
        { phone: number, otp: "246810" },
        { phone: "+12025550112", otp: "135790" },
        { phone: "+12025550113", otp: "222222" },
      ],
    },
    status: 200,
  });
  assert.equal(seeded.body.$id, projectA);
  const afterSeed = await api(runtime, "GET", "/v1/project/mock-phones", { key: fullKeyA, status: 200 });
  assert.equal(afterSeed.body.total, 3);
  assert.deepEqual(
    afterSeed.body.mockNumbers.map((entry) => [entry.number, entry.otp]),
    [
      [number, "246810"],
      ["+12025550112", "135790"],
      ["+12025550113", "222222"],
    ],
  );
  const duplicateSeed = await api(runtime, "PATCH", "/v1/projects/" + projectA + "/auth/mock-numbers", {
    project: "console",
    cookie: consoleCookie,
    json: {
      numbers: [
        { phone: number, otp: "111111" },
        { phone: number, otp: "222222" },
      ],
    },
    status: 400,
  });
  assert.equal(duplicateSeed.body.type, "general_bad_request");
  const tooMany = await api(runtime, "PATCH", "/v1/projects/" + projectA + "/auth/mock-numbers", {
    project: "console",
    cookie: consoleCookie,
    json: {
      numbers: Array.from({ length: 11 }, (_, index) => ({
        phone: "+120255512" + String(10 + index),
        otp: "123456",
      })),
    },
    status: 400,
  });
  assert.equal(tooMany.body.type, "general_argument_invalid");
  const reset = await api(runtime, "PATCH", "/v1/projects/" + projectA + "/auth/mock-numbers", {
    project: "console",
    cookie: consoleCookie,
    json: { numbers: [] },
    status: 200,
  });
  assert.equal(reset.body.$id, projectA);
  const afterReset = await api(runtime, "GET", "/v1/project/mock-phones", { key: fullKeyA, status: 200 });
  assert.equal(afterReset.body.total, 0);
  assert.equal(untouchedB.body.total, 1);
  passed("mock_numbers_replacement_seeds_and_resets");

  // Re-seed the OTP records used by the account flows.
  await api(runtime, "PATCH", "/v1/projects/" + projectA + "/auth/mock-numbers", {
    project: "console",
    cookie: consoleCookie,
    json: {
      numbers: [
        { phone: number, otp: "246810" },
        { phone: "+12025550112", otp: "135790" },
        { phone: "+12025550113", otp: "222222" },
      ],
    },
    status: 200,
  });

  // --- OTP issue and verify through the account phone routes --------------

  const token = await api(runtime, "POST", "/v1/account/tokens/phone", {
    key: fullKeyA,
    json: { userId: "unique()", phone: number },
    status: 201,
  });
  // The token route hands clients the encoded `{id, secret}` store
  // (Account/Tokens/Phone/Create.php:285-290), not the bare OTP.
  assert.equal(tokenOtp(token), "246810", "the trusted key receives the mock OTP");
  const userId = token.body.userId;
  assert.equal(JSON.parse(Buffer.from(token.body.secret, "base64").toString("utf8")).id, userId);

  const wrongOtp = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId, secret: "000000" },
    status: 401,
  });
  assert.equal(wrongOtp.body.type, "user_invalid_token");
  const crossOtp = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId, secret: "222222" },
    status: 401,
  });
  assert.equal(crossOtp.body.type, "user_invalid_token");
  const session = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId, secret: "246810" },
    status: 201,
  });
  assert.equal(session.body.provider, "phone");
  assert.deepEqual(session.body.factors, ["phone"]);
  const cookie = Object.entries(session.cookies)
    .filter(([name]) => name.startsWith("a_session_"))
    .map(([name, value]) => name + "=" + value)[0];
  assert.ok(cookie, "the phone exchange sets a session cookie");
  const account = await api(runtime, "GET", "/v1/account", { project: projectA, cookie, status: 200 });
  assert.equal(account.body.phone, number);
  assert.equal(account.body.phoneVerification, true);
  const replay = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId, secret: "246810" },
    status: 401,
  });
  assert.equal(replay.body.type, "user_invalid_token");
  passed("mock_phone_otp_issues_and_exchanges_a_phone_session");

  // Verification issue + confirm uses the same seeded OTP.
  const verifyCookie = sessionCookie(projectA, "verify-phone-user", "verify-phone-secret", "verify-phone-session");
  const verification = await api(runtime, "POST", "/v1/account/verifications/phone", {
    project: projectA,
    cookie: verifyCookie,
    status: 201,
  });
  assert.equal(verification.body.secret, "135790");
  const rejected = await api(runtime, "PUT", "/v1/account/verifications/phone", {
    project: projectA,
    json: { userId: "verify-phone-user", secret: "000000" },
    status: 401,
  });
  assert.equal(rejected.body.type, "user_invalid_token");
  const confirmed = await api(runtime, "PUT", "/v1/account/verifications/phone", {
    project: projectA,
    json: { userId: "verify-phone-user", secret: "135790" },
    status: 200,
  });
  assert.equal(confirmed.body.userId, "verify-phone-user");
  const verified = await api(runtime, "GET", "/v1/account", { project: projectA, cookie: verifyCookie, status: 200 });
  assert.equal(verified.body.phoneVerification, true);
  const confirmReplay = await api(runtime, "PUT", "/v1/account/verifications/phone", {
    project: projectA,
    json: { userId: "verify-phone-user", secret: "135790" },
    status: 401,
  });
  assert.equal(confirmReplay.body.type, "user_invalid_token");
  passed("mock_phone_otp_sends_and_confirms_phone_verification");

  // A mock number in project B must not supply project A's OTP.
  const crossProjectToken = await api(runtime, "POST", "/v1/account/tokens/phone", {
    key: fullKeyA,
    json: { userId: "unique()", phone: otherNumber },
    status: 201,
  });
  assert.notEqual(tokenOtp(crossProjectToken), "777777");
  const crossProjectSession = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId: crossProjectToken.body.userId, secret: "777777" },
    status: 401,
  });
  assert.equal(crossProjectSession.body.type, "user_invalid_token");
  passed("mock_phone_otps_do_not_cross_projects");

  // --- Removed numbers stop supplying the OTP -----------------------------

  await api(runtime, "DELETE", "/v1/project/mock-phones/" + encoded, { key: fullKeyA, status: 204 });
  const deleteEvent = await db
    .prepare(
      "SELECT event,audit_event FROM platform_outbox WHERE project_id=? AND audit_event='project.mock-phone.delete' ORDER BY id DESC LIMIT 1",
    )
    .bind(projectA)
    .first();
  assert.equal(deleteEvent.event, "mock-phones." + number + ".delete");
  const deletedAgain = await api(runtime, "DELETE", "/v1/project/mock-phones/" + encoded, {
    key: fullKeyA,
    status: 404,
  });
  assert.equal(deletedAgain.body.type, "mock_number_not_found");
  const fallbackToken = await api(runtime, "POST", "/v1/account/tokens/phone", {
    key: fullKeyA,
    json: { userId: "unique()", phone: number },
    status: 201,
  });
  assert.notEqual(tokenOtp(fallbackToken), "246810");
  const staleOtp = await api(runtime, "PUT", "/v1/account/sessions/phone", {
    project: projectA,
    json: { userId: fallbackToken.body.userId, secret: "246810" },
    status: 401,
  });
  assert.equal(staleOtp.body.type, "user_invalid_token");
  passed("deleted_mock_phone_stops_supplying_its_otp");

  // --- Message capture and listing ----------------------------------------

  outbound.length = 0;
  const captured = await api(runtime, "POST", "/v1/messaging/providers/mock-capture/test", {
    key: fullKeyA,
    json: { to: "+12025550111", subject: "Proof subject", content: "Your code is 246810" },
    status: 204,
  });
  assert.equal(captured.text, "");
  const sent = outbound.findLast((entry) => entry.url === "http://127.0.0.1:8787/mock-provider");
  assert.ok(sent, "the mock provider endpoint received the message");
  assert.equal(sent.method, "POST");
  assert.deepEqual(JSON.parse(sent.body), {
    to: "+12025550111",
    subject: "Proof subject",
    content: "Your code is 246810",
    provider: "mock",
    channel: "sms",
  });
  assert.ok(!sent.headers.authorization, "the mock provider carries no credentials");

  const messages = await api(runtime, "GET", "/v1/messaging/messages", { key: fullKeyA, status: 200 });
  assert.equal(messages.body.total, 1);
  assert.equal(messages.body.messages[0].$id, "captured-sms");
  assert.equal(messages.body.messages[0].status, "sent");
  assert.equal(messages.body.messages[0].data.content, "Your code is 246810");
  const otherMessages = await api(runtime, "GET", "/v1/messaging/messages", { project: projectB, key: fullKeyB, status: 200 });
  assert.equal(otherMessages.body.total, 0);
  passed("mock_provider_captures_and_messages_list");

  process.stdout.write(
    JSON.stringify({ suite: "mock-service-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}