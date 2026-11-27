// Usage:
//   node crates/fullboard/migration/fixtures/account-access-proof.mjs \
//     crates/fullboard/worker/build /tmp/account-access-proof-data \
//     target/debug/fullboard-migration
//
// Proves the user activity record of `app/controllers/shared/api.php` (step 6,
// f5ceb0b9) and the response-format shaping of the account model:
//   - an authenticated request whose user was last seen more than
//     `APP_USER_ACCESS` (24 h) ago stores `accessedAt` and a new `$updatedAt`
//     (the reference's `updateDocument`), while the response of that request
//     carries the new `accessedAt` and the previous `$updatedAt`, which is what
//     the reference's in-memory user holds;
//   - a request within 24 h of the last record writes nothing, the next request
//     after 24 h writes again (the bound is enforced by the `UPDATE` itself);
//   - the record happens before the scope check: a session refused by a route
//     scope is still recorded;
//   - a project key request, a guest request and an impersonated request never
//     record the target user's activity;
//   - the write is tenant-scoped: the same user ID in another project keeps its
//     own `accessedAt`;
//   - `X-Appwrite-Response-Format: 1.8.0` removes `impersonator` and
//     `impersonatorUserId` from the account model (response filter V21) on
//     `GET /v1/account` and `PATCH /v1/account/mfa`, and the current format keeps them;
//   - with abuse checks disabled (`_APP_OPTIONS_ABUSE=disabled`), the JWT
//     route still reports its limit through `TimeLimit::peek()` without
//     counting: `X-RateLimit-Limit: 120` and `X-RateLimit-Remaining: 119` on
//     every call;
//   - `PUT /v1/account/mfa/challenges` answers with the stored session
//     document: `current` is false and `countryName` is empty (the Session
//     model defaults; MFA/Challenges/Update.php never sets them).
//
// Prerequisites: a fresh `worker-build` bundle, Node 24 and the
// `fullboard-migration` binary (`projects-sql`/`users-sql` importers).
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node account-access-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const projectA = "parity-mfa-a";
const projectB = "parity-mfa-b";
const userId = "mfa-user";
const targetId = "mfa-totp";
const secret = "synthetic-session-mfa-main";
const fixtureDate = "2026-03-01T00:00:00.000+00:00";
const apiKey = "standard_account_access_proof";
const opensslKey = "account-access-proof-openssl-key";
const DAY = 24 * 60 * 60 * 1000;
const results = [];
const passed = (scenario) => {
  results.push({ id: "account-access-proof:" + scenario, status: "passed" });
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
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "account-access-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_OLDEST: "1",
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
  return found.find((path) => path.includes("/d1/") && !path.endsWith("metadata.sqlite")) || found[0] || null;
}

const session = (user = userId, value = secret) =>
  Buffer.from(JSON.stringify({ id: user, secret: value })).toString("base64");

let db;

async function request(method, path, { project = projectA, headers = {}, json, status = 200 } = {}) {
  const init = { method, headers: { "x-appwrite-project": project, ...headers } };
  if (json !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, init);
  const text = await response.text();
  let body = text;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    body = text;
  }
  assert.equal(response.status, status, `${method} ${path}: ${text}`);
  return body;
}

async function stored(project = projectA, user = userId) {
  const row = await db
    .prepare("SELECT account_profile FROM platform_users WHERE project_id=? AND id=?")
    .bind(project, user)
    .first();
  const profile = JSON.parse(row.account_profile);
  return { accessedAt: profile.accessedAt, updatedAt: profile.$updatedAt, profile };
}

async function setAccessed(value, project = projectA, user = userId) {
  await db
    .prepare(
      "UPDATE platform_users SET account_profile=json_set(account_profile,'$.accessedAt',?3,'$.\"$updatedAt\"',?3) WHERE project_id=?1 AND id=?2",
    )
    .bind(project, user, value)
    .run();
}

const recent = (value) => Math.abs(Date.parse(value) - Date.now()) < 60_000;

try {
  const probe = await runtime.getD1Database("PLATFORM");
  await probe.prepare("SELECT 1 AS one").first();
  const file = sqliteFile(resolve(dataDirectory));
  assert.ok(file, "Miniflare created a D1 sqlite database");
  const local = new DatabaseSync(file);
  local.exec("PRAGMA foreign_keys=ON;");
  const migrations = resolve(here, "../../worker/migrations");
  for (const migration of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    local.exec(readFileSync(resolve(migrations, migration), "utf8"));
  }
  const environment = { ...process.env, _APP_OPENSSL_KEY_V1: opensslKey, _APP_OPENSSL_KEY_CURRENT: "1" };
  const importFixture = (mode, input) =>
    execFileSync(importer, [mode], { input, env: environment, maxBuffer: 8 * 1024 * 1024 }).toString();
  const users = readFileSync(resolve(here, "account-mfa-users.jsonl"), "utf8").trim().split("\n");
  // The same user, ID and session secret in the second project: the tenant twin.
  const twin = JSON.parse(users[0]);
  twin.projectId = projectB;
  local.exec(importFixture("projects-sql", readFileSync(resolve(here, "account-mfa-projects.jsonl"))));
  local.exec(importFixture("users-sql", [...users, JSON.stringify(twin)].join("\n") + "\n"));
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)")
    .bind(projectA, "account-access-proof", createHash("sha256").update(apiKey).digest("hex"), '["users.read"]', "{}")
    .run();
  assert.equal((await stored()).accessedAt, fixtureDate);
  assert.equal((await stored(projectB)).accessedAt, fixtureDate);

  // ------------------------------------------------- first request records
  const first = await request("GET", "/account", { headers: { "x-appwrite-session": session() } });
  assert.ok(recent(first.accessedAt), `accessedAt ${first.accessedAt} is now`);
  assert.equal(first.$updatedAt, fixtureDate, "the request's own user keeps its loaded $updatedAt");
  const afterFirst = await stored();
  assert.equal(afterFirst.accessedAt, first.accessedAt);
  assert.equal(afterFirst.updatedAt, first.accessedAt, "updateDocument moves the stored $updatedAt");
  passed("stale_user_records_access_and_updated_at");

  // ------------------------------------------------- within 24 h: no write
  const second = await request("GET", "/account", { headers: { "x-appwrite-session": session() } });
  assert.equal(second.accessedAt, first.accessedAt);
  assert.equal(second.$updatedAt, first.accessedAt, "the next request reads the recorded $updatedAt");
  assert.deepEqual(await stored(), afterFirst);
  const almost = new Date(Date.now() - DAY + 60 * 60 * 1000).toISOString().replace("Z", "+00:00");
  await setAccessed(almost);
  await request("GET", "/account", { headers: { "x-appwrite-session": session() } });
  assert.equal((await stored()).accessedAt, almost, "23 h after the last record nothing is written");
  passed("record_is_bounded_to_once_per_day");

  const old = new Date(Date.now() - DAY - 60 * 1000).toISOString().replace("Z", "+00:00");
  await setAccessed(old);
  await request("GET", "/account/prefs", { headers: { "x-appwrite-session": session() } });
  assert.ok(recent((await stored()).accessedAt), "24 h after the last record the next request writes again");
  passed("record_repeats_after_a_day");

  // ------------------------------------------- refused by scope, still recorded
  await setAccessed(old);
  const refused = await request("GET", "/users", { headers: { "x-appwrite-session": session() }, status: 401 });
  assert.equal(refused.type, "general_unauthorized_scope");
  assert.ok(recent((await stored()).accessedAt), "step 6 precedes the scope check");
  passed("scope_refusal_still_records");

  // --------------------------------------------------- key and guest: no user
  await setAccessed(old);
  await request("GET", "/users/" + userId, { headers: { "x-appwrite-key": apiKey } });
  await request("GET", "/account", { status: 401 });
  assert.equal((await stored()).accessedAt, old, "a key or guest request has no user to record");
  passed("key_and_guest_requests_do_not_record");

  // ------------------------------------------------------------- isolation
  assert.equal((await stored(projectB)).accessedAt, fixtureDate, "the twin user in the other project is untouched");
  const twinRead = await request("GET", "/account", { project: projectB, headers: { "x-appwrite-session": session() } });
  assert.ok(recent(twinRead.accessedAt));
  assert.equal((await stored()).accessedAt, old, "recording the twin leaves the first project alone");
  passed("record_is_project_scoped");

  // --------------------------------------------------- impersonation: skipped
  await db
    .prepare("UPDATE platform_users SET account_profile=json_set(account_profile,'$.impersonator',json('true')) WHERE project_id=? AND id=?")
    .bind(projectA, userId)
    .run();
  await setAccessed(fixtureDate, projectA, targetId);
  const impersonated = await request("GET", "/account", {
    headers: { "x-appwrite-session": session(), "x-appwrite-impersonate-user-id": targetId },
  });
  assert.equal(impersonated.$id, targetId);
  assert.equal(impersonated.impersonatorUserId, userId);
  assert.equal((await stored(projectA, targetId)).accessedAt, fixtureDate, "an impersonated target is not recorded");
  await db
    .prepare("UPDATE platform_users SET account_profile=json_set(account_profile,'$.impersonator',json('false')) WHERE project_id=? AND id=?")
    .bind(projectA, userId)
    .run();
  passed("impersonated_request_does_not_record");

  // ---------------------------------------------------- response format V21
  const current = await request("GET", "/account", { headers: { "x-appwrite-session": session() } });
  assert.ok("impersonator" in current && "impersonatorUserId" in current);
  const legacy = await request("GET", "/account", {
    headers: { "x-appwrite-session": session(), "x-appwrite-response-format": "1.8.0" },
  });
  assert.ok(!("impersonator" in legacy) && !("impersonatorUserId" in legacy), JSON.stringify(legacy));
  assert.equal(legacy.$id, userId);
  const enabled = await request("PATCH", "/account/mfa", {
    headers: { "x-appwrite-session": session(), "x-appwrite-response-format": "1.8.0" },
    json: { mfa: false },
  });
  assert.equal(enabled.mfa, false);
  assert.ok(!("impersonator" in enabled) && !("impersonatorUserId" in enabled), JSON.stringify(enabled));
  passed("response_format_1_8_drops_impersonator_fields");

  // ------------------------------------------------ rate-limit headers peek
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/account/jwts", {
      method: "POST",
      headers: { "x-appwrite-project": projectA, "x-appwrite-session": session() },
    });
    await response.text();
    assert.equal(response.status, 201);
    assert.equal(response.headers.get("x-ratelimit-limit"), "120");
    assert.equal(response.headers.get("x-ratelimit-remaining"), "119", "a peek does not count the request");
    assert.match(response.headers.get("x-ratelimit-reset") ?? "", /^\d+$/);
  }
  passed("disabled_abuse_still_reports_peeked_limits");

  // -------------------------------------------- challenge verify session model
  const codes = await request("POST", "/account/mfa/recovery-codes", {
    headers: { "x-appwrite-session": session() },
    status: 201,
  });
  const challenge = await request("POST", "/account/mfa/challenges", {
    headers: { "x-appwrite-session": session() },
    json: { factor: "recoveryCode" },
    status: 201,
  });
  const verified = await request("PUT", "/account/mfa/challenges", {
    headers: { "x-appwrite-session": session() },
    json: { challengeId: challenge.$id, otp: codes.recoveryCodes[0] },
  });
  assert.equal(verified.$id, "mfa-session-main");
  assert.equal(verified.current, false);
  assert.equal(verified.countryName, "");
  passed("challenge_verify_returns_stored_session_defaults");

  console.log(JSON.stringify({ scenarios: results }, null, 2));
} catch (error) {
  console.error("account-access-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}
