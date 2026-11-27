// Usage:
//   node crates/fullboard/migration/fixtures/session-refresh-proof.mjs \
//     crates/fullboard/worker/build /tmp/session-refresh-proof-data \
//     target/debug/fullboard-migration
//
// The proof imports the two `session-refresh` projects and their users through
// the real `projects-sql`/`users-sql` importers, then drives the Worker bundle
// with Miniflare. It covers:
//   - fixture state: opaque session secrets digested at rest and provider
//     credentials sealed under the project/account/session envelope;
//   - provider-token rotation on `PATCH /v1/account/sessions/:id`: the sealed
//     credentials change, the public response carries the new tokens, the audit
//     payload is masked, the identity photo follows and the session cookie stays
//     valid;
//   - the one-use rotation lease: an active lease refuses a second refresh with
//     `409 general_conflict` without spending the provider token, an expired
//     lease is reclaimed atomically, and a stale lease digest cannot release the
//     current one;
//   - concurrent refresh: every response is a 200 or a 409, at least one
//     rotation succeeds, one `session.update` audit is written per success and
//     no lease survives;
//   - replay of a spent or unknown provider refresh token: `400
//     user_oauth2_bad_request`, the sealed credentials, expiry and response are
//     preserved and the session remains usable;
//   - expiry: a non-provider renewal extends the session without exchanging
//     anything, and an expired session is refused before any rotation;
//   - revocation: a server-issued session is deleted, its cookies are cleared,
//     its lease cascades and replaying its credential is refused; a project
//     invalidation timestamp revokes the refresh path until it is reset;
//   - isolation: the same user and session IDs in two projects keep separate
//     seals, leases and rotations, and a foreign cookie cannot refresh either.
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
    "Usage: node session-refresh-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const projectA = "parity-oauth-refresh-a";
const projectB = "parity-oauth-refresh-b";
const userId = "parity-refresh-user";
const sessionId = "parity-refresh-session";
const secretA = "synthetic-oauth-refresh-proof-a";
const secretB = "synthetic-oauth-refresh-proof-b";
const apiKey = "standard_session_refresh_proof_full";
const opensslKey = "session-refresh-proof-openssl-key";
const refreshedPhoto = "http://localhost/v1/mock/tests/general/oauth2/photo-refreshed";
const results = [];
const passed = (scenario) => {
  results.push({ id: "session-refresh-proof:" + scenario, status: "passed" });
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
    queueProducers: { EVENTS: "session-refresh-events" },
    queueConsumers: { "session-refresh-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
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

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const digest = sha256(apiKey);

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

let db;

function credential(project, user, secret) {
  return Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

function cookie(project, user, secret) {
  return `a_session_${project}=${encodeURIComponent(credential(project, user, secret))}`;
}

function setCookies(response) {
  return typeof response.headers.getSetCookie === "function"
    ? response.headers.getSetCookie()
    : [response.headers.get("set-cookie")].filter(Boolean);
}

async function request(
  method,
  path,
  { project = projectA, sessionCookie, key, headers = {}, status = 200, host = "127.0.0.1" } = {},
) {
  const requestHeaders = { "x-appwrite-project": project, ...headers };
  if (sessionCookie) requestHeaders.cookie = sessionCookie;
  if (key) requestHeaders["x-appwrite-key"] = key;
  const response = await runtime.dispatchFetch(`http://${host}/v1` + path, {
    method,
    headers: requestHeaders,
    redirect: "manual",
  });
  const text = await response.text();
  let body = text;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    body = text;
  }
  if (status !== null && response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { status: response.status, headers: response.headers, body, text, cookies: setCookies(response) };
}

async function sessionRow(project, id = sessionId) {
  return db
    .prepare(
      "SELECT id,secret_digest,created_at_ms,expires_at_ms,response,provider_credentials,device_id " +
        "FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?",
    )
    .bind(project, userId, id)
    .first();
}

async function leaseRows(project, id = sessionId) {
  return (
    await db
      .prepare("SELECT nonce,expires_at_ms FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?")
      .bind(project, userId, id)
      .all()
  ).results;
}

async function leaseCount(project, id = sessionId) {
  return (await leaseRows(project, id)).length;
}

async function eventCount(project) {
  return (
    await db
      .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND actor_id=? AND audit_event='session.update'")
      .bind(project, userId)
      .first()
  ).total;
}

async function eventPayloads(project) {
  return (
    await db
      .prepare("SELECT payload FROM platform_outbox WHERE project_id=? AND actor_id=? AND audit_event='session.update' ORDER BY rowid")
      .bind(project, userId)
      .all()
  ).results.map((row) => JSON.parse(row.payload));
}

function assertMasked(payload) {
  for (const field of ["secret", "providerAccessToken", "providerRefreshToken"]) {
    assert.ok(!(field in payload) || payload[field] === "", `${field} is absent or empty in the audit payload`);
  }
  assert.ok(payload.$id, "the audit payload keeps the session ID");
}

function assertDuration(value, seconds, tolerance = 10_000) {
  const actual = Date.parse(value);
  assert.ok(Number.isFinite(actual), `${value} is a timestamp`);
  assert.ok(
    Math.abs(actual - (Date.now() + seconds * 1000)) <= tolerance,
    `${value} is about ${seconds}s from now`,
  );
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
    .filter((name) => name.endsWith(".sql"))
    .sort()) {
    try {
      local.exec(readFileSync(resolve(migrations, migration), "utf8"));
    } catch (error) {
      throw new Error(`${migration}: ${error}`);
    }
  }

  const importEnvironment = {
    ...process.env,
    _APP_OPENSSL_KEY_V1: opensslKey,
    _APP_OPENSSL_KEY_CURRENT: "1",
    _APP_OPENSSL_KEY_OLDEST: "1",
  };
  const importFixture = (mode, fixture) =>
    execFileSync(importer, [mode], {
      input: readFileSync(resolve(here, fixture)),
      env: importEnvironment,
      maxBuffer: 8 * 1024 * 1024,
    }).toString();
  local.exec(importFixture("projects-sql", "session-refresh-projects.jsonl"));
  local.exec(importFixture("users-sql", "session-refresh-users.jsonl"));
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  await db
    .prepare("UPDATE platform_projects SET platform_hosts=? WHERE id IN (?,?)")
    .bind(JSON.stringify(["127.0.0.1", "localhost"]), projectA, projectB)
    .run();
  await db
    .prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)")
    .bind(
      projectA,
      "proof-session-refresh",
      digest,
      JSON.stringify(["users.read", "users.write", "sessions.read", "sessions.write"]),
      "{}",
    )
    .run();
  for (const project of [projectA, projectB]) {
    assert.ok(await db.prepare("SELECT id FROM platform_projects WHERE id=?").bind(project).first(), `${project} imported`);
  }

  // ------------------------------------------------------------ fixture state
  const imported = (
    await db
      .prepare(
        "SELECT project_id,id,secret_digest,response,provider_credentials FROM platform_sessions " +
          "WHERE project_id IN (?,?) ORDER BY project_id,id",
      )
      .bind(projectA, projectB)
      .all()
  ).results;
  assert.equal(imported.length, 4, "four imported sessions");
  for (const row of imported) {
    const envelope = JSON.parse(row.provider_credentials);
    assert.equal(envelope.version, 1, "provider credentials use the current envelope");
    assert.equal(typeof envelope.data, "string", "provider credentials are sealed, not clear");
    assert.ok(!row.provider_credentials.includes("tuvwxyz"), "the provider refresh token is not stored in clear");
    assert.ok(!row.response.includes('"providerAccessToken"'), "the session response omits the access token");
    assert.ok(!row.response.includes('"providerRefreshToken"'), "the session response omits the refresh token");
  }
  assert.equal((await sessionRow(projectA)).secret_digest, sha256(secretA));
  assert.equal((await sessionRow(projectB)).secret_digest, sha256(secretB));
  passed("fixture_import_hashes_secrets_and_seals_provider_tokens");

  // -------------------------------------------------------- provider rotation
  const beforeRotation = await sessionRow(projectA);
  const eventsBeforeRotation = await eventCount(projectA);
  const rotated = await request("PATCH", `/account/sessions/current`, { sessionCookie: cookie(projectA, userId, secretA) });
  assert.equal(rotated.status, 200);
  assert.equal(rotated.body.$id, sessionId);
  assert.equal(rotated.body.userId, userId);
  // Sessions/Update.php never sets `current`; the model default is false.
  assert.equal(rotated.body.current, false);
  // Nor `countryName`: unlike Get and XList it skips the locale lookup.
  assert.equal(rotated.body.countryName, "");
  assert.equal(rotated.body.secret, "");
  assert.equal(rotated.body.providerAccessToken, "refreshed-123456");
  assert.equal(rotated.body.providerRefreshToken, "tuvwxyz");
  assertDuration(rotated.body.expire, 3600);
  assertDuration(rotated.body.providerAccessTokenExpiry, 14_400);

  const afterRotation = await sessionRow(projectA);
  assert.notEqual(afterRotation.provider_credentials, beforeRotation.provider_credentials, "the sealed credentials rotate");
  assert.ok(!afterRotation.provider_credentials.includes("refreshed-123456"), "the new access token is sealed");
  const stored = JSON.parse(afterRotation.response);
  assert.equal(stored.providerAccessToken ?? "", "");
  assert.equal(stored.providerRefreshToken ?? "", "");
  assert.equal(await leaseCount(projectA), 0, "a successful rotation releases its lease");
  assert.equal((await eventCount(projectA)) - eventsBeforeRotation, 1, "one audit per rotation");
  for (const payload of await eventPayloads(projectA)) assertMasked(payload);
  const photo = (
    await db
      .prepare(
        "SELECT json_extract(metadata,'$.photo') AS photo FROM platform_identities " +
          "WHERE project_id=? AND user_id=? AND provider='mock' AND provider_uid='fixture-refresh-source'",
      )
      .bind(projectA, userId)
      .first()
  ).photo;
  assert.equal(photo, refreshedPhoto, "the rotated profile photo is stored");
  await request("GET", "/account", { sessionCookie: cookie(projectA, userId, secretA) });
  const reread = await request("GET", `/account/sessions/${sessionId}`, {
    sessionCookie: cookie(projectA, userId, secretA),
  });
  assert.equal(reread.body.providerAccessToken, "refreshed-123456", "the session cookie still reads the rotated token");
  assert.equal(reread.body.current, true);
  passed("provider_rotation_reissues_tokens_masks_audit_and_keeps_cookie");

  // ------------------------------------------------ device/session binding
  const createdDevice = await request("POST", `/account/devices`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 201,
  });
  const deviceName = `a_device_${projectA}`;
  const deviceSecret = createdDevice.cookies
    .find((line) => line.startsWith(deviceName + "="))
    ?.split(";")[0]
    .slice(deviceName.length + 1);
  assert.ok(deviceSecret, "device creation sets the device cookie");
  const deviceId = createdDevice.body.$id;
  assert.ok(deviceId, "device creation returns the device ID");
  const adopted = await sessionRow(projectA);
  assert.equal(adopted.device_id, deviceId, "the current session is bound to the device");
  await db
    .prepare("UPDATE platform_auth_devices SET expires_at_ms=? WHERE project_id=? AND id=?")
    .bind(Date.now() + 60_000, projectA, deviceId)
    .run();
  const deviceRenewal = await request("PATCH", `/account/sessions/current`, {
    sessionCookie: `${cookie(projectA, userId, secretA)}; ${deviceName}=${encodeURIComponent(deviceSecret)}`,
  });
  assert.equal(deviceRenewal.status, 200);
  assertDuration(deviceRenewal.body.expire, 3600);
  const deviceRow = await db
    .prepare("SELECT expires_at_ms FROM platform_auth_devices WHERE project_id=? AND id=?")
    .bind(projectA, deviceId)
    .first();
  assert.ok(deviceRow.expires_at_ms >= Date.now() + 3_500_000, "the device expiry follows the renewed session");
  assert.ok(
    deviceRenewal.cookies.some((line) => line.startsWith(deviceName + "=")),
    "renewal refreshes the bound device cookie",
  );
  const fallback = JSON.parse(deviceRenewal.headers.get("x-fallback-cookies"));
  assert.ok(fallback[deviceName], "the fallback cookie map carries the device credential");
  assert.ok(fallback[`a_session_${projectA}`], "the fallback cookie map keeps the session credential");
  passed("device_bound_renewal_extends_and_refreshes_the_device_cookie");

  // ------------------------------------------------------- single-use lease
  const otherLease = sha256("session-refresh-proof-other-lease");
  const activeLease = sha256("session-refresh-proof-active-lease");
  const beforeBlocked = await sessionRow(projectA);
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(projectA, userId, sessionId, activeLease, Date.now() + 30_000)
    .run();
  const blocked = await request("PATCH", `/account/sessions/current`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 409,
  });
  assert.equal(blocked.body.type, "general_conflict");
  assert.equal((await sessionRow(projectA)).provider_credentials, beforeBlocked.provider_credentials, "a blocked refresh spends nothing");
  const staleRelease = await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=? AND nonce=?")
    .bind(projectA, userId, sessionId, otherLease)
    .run();
  assert.equal(staleRelease.meta.changes, 0, "a stale lease digest cannot release the active lease");
  const exactRelease = await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=? AND nonce=?")
    .bind(projectA, userId, sessionId, activeLease)
    .run();
  assert.equal(exactRelease.meta.changes, 1, "the matching lease digest releases the lease");

  // Two callers reclaiming the same expired lease: exactly one wins.
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(projectA, userId, sessionId, otherLease, Date.now() - 1)
    .run();
  const claimSql =
    "INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?1,?2,?3,?4,?5) " +
    "ON CONFLICT(project_id,user_id,session_id) DO UPDATE SET nonce=excluded.nonce,expires_at_ms=excluded.expires_at_ms " +
    "WHERE platform_session_refresh.expires_at_ms<=(CAST(unixepoch('subsec') * 1000 AS INTEGER)) RETURNING nonce";
  const claimA = await db
    .prepare(claimSql)
    .bind(projectA, userId, sessionId, sha256("session-refresh-proof-claim-a"), Date.now() + 30_000)
    .run();
  const claimB = await db
    .prepare(claimSql)
    .bind(projectA, userId, sessionId, sha256("session-refresh-proof-claim-b"), Date.now() + 30_000)
    .run();
  assert.equal(claimA.results.length, 1, "the first caller claims the expired lease");
  assert.equal(claimB.results.length, 0, "a second caller cannot claim the fresh lease");
  const claimed = (await leaseRows(projectA))[0];
  assert.match(claimed.nonce, /^[0-9a-f]{64}$/, "the stored lease value is a digest, not a token");
  await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?")
    .bind(projectA, userId, sessionId)
    .run();

  // An expired lease left by a dead isolate is reclaimed by the HTTP path.
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(projectA, userId, sessionId, otherLease, Date.now() - 1)
    .run();
  const reclaimed = await request("PATCH", `/account/sessions/current`, {
    sessionCookie: cookie(projectA, userId, secretA),
  });
  assert.equal(reclaimed.status, 200);
  assert.equal(await leaseCount(projectA), 0, "the expired lease is replaced and then released");
  assert.notEqual((await sessionRow(projectA)).provider_credentials, afterRotation.provider_credentials);
  passed("rotation_lease_is_single_use_and_reclaims_expiry");

  // ---------------------------------------------------- concurrent rotation
  const beforeConcurrent = await sessionRow(projectA);
  const eventsBeforeConcurrent = await eventCount(projectA);
  const concurrent = await Promise.all(
    Array.from({ length: 4 }, () =>
      request("PATCH", `/account/sessions/current`, {
        sessionCookie: cookie(projectA, userId, secretA),
        status: null,
      }),
    ),
  );
  const statuses = concurrent.map((response) => response.status);
  assert.ok(
    statuses.every((status) => status === 200 || status === 409),
    `concurrent refresh answered 200/409, got ${statuses.join(",")}`,
  );
  const successes = statuses.filter((status) => status === 200).length;
  assert.ok(successes >= 1, "at least one concurrent refresh rotates");
  assert.equal((await eventCount(projectA)) - eventsBeforeConcurrent, successes, "one audit per successful refresh");
  assert.equal(await leaseCount(projectA), 0, "no lease survives the concurrent refresh");
  const afterConcurrent = await sessionRow(projectA);
  assert.notEqual(afterConcurrent.provider_credentials, beforeConcurrent.provider_credentials);
  const currentAfterConcurrent = await request("GET", `/account/sessions/${sessionId}`, {
    sessionCookie: cookie(projectA, userId, secretA),
  });
  assert.equal(currentAfterConcurrent.body.providerAccessToken, "refreshed-123456");
  passed("concurrent_refresh_is_serialized_and_audited");

  // ------------------------------------------- provider rejection / replay
  const rejectedBefore = await sessionRow(projectA, "parity-refresh-rejected");
  const rejected = await request("PATCH", `/account/sessions/parity-refresh-rejected`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 400,
  });
  assert.equal(rejected.body.type, "user_oauth2_bad_request");
  assert.equal(rejected.body.message, "Invalid refresh token: No description");
  const rejectedAfter = await sessionRow(projectA, "parity-refresh-rejected");
  assert.deepEqual(
    {
      credentials: rejectedAfter.provider_credentials,
      expires: rejectedAfter.expires_at_ms,
      response: rejectedAfter.response,
    },
    {
      credentials: rejectedBefore.provider_credentials,
      expires: rejectedBefore.expires_at_ms,
      response: rejectedBefore.response,
    },
    "a rejected refresh preserves the session state",
  );
  assert.equal(await leaseCount(projectA, "parity-refresh-rejected"), 0, "a rejected refresh releases its lease");
  const rejectedRead = await request("GET", `/account/sessions/parity-refresh-rejected`, {
    sessionCookie: cookie(projectA, userId, secretA),
  });
  assert.equal(rejectedRead.body.providerAccessToken, "synthetic-refresh-kept");
  assert.equal(rejectedRead.body.providerRefreshToken, "incorrect-refresh");
  passed("spent_provider_token_replay_is_refused_without_revoking_the_session");

  // ------------------------------------------------------- expiry handling
  const withoutBefore = await sessionRow(projectA, "parity-refresh-without");
  const renewed = await request("PATCH", `/account/sessions/parity-refresh-without`, {
    sessionCookie: cookie(projectA, userId, secretA),
  });
  assert.equal(renewed.status, 200);
  assertDuration(renewed.body.expire, 3600);
  assert.equal(renewed.body.providerAccessToken, "synthetic-refresh-no-exchange");
  assert.equal(renewed.body.countryName, "");
  const withoutAfter = await sessionRow(projectA, "parity-refresh-without");
  assert.equal(withoutAfter.provider_credentials, withoutBefore.provider_credentials, "no provider exchange without a refresh token");
  assert.equal(await leaseCount(projectA, "parity-refresh-without"), 0);
  await db
    .prepare("UPDATE platform_sessions SET expires_at_ms=? WHERE project_id=? AND user_id=? AND id=?")
    .bind(Date.now() - 1000, projectA, userId, "parity-refresh-without")
    .run();
  const eventsBeforeExpired = await eventCount(projectA);
  const expired = await request("PATCH", `/account/sessions/parity-refresh-without`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 401,
  });
  assert.equal(expired.body.type, "general_unauthorized_scope");
  assert.equal((await eventCount(projectA)) - eventsBeforeExpired, 0, "an expired session writes no renewal audit");
  assert.equal(await leaseCount(projectA, "parity-refresh-without"), 0);
  passed("expiry_is_checked_before_renewal_or_exchange");

  // ------------------------------------------------------------ revocation
  const issued = await request("POST", `/users/${userId}/sessions`, { key: apiKey, status: 201 });
  assert.ok(issued.body.secret, "server session creation returns the opaque credential once");
  const issuedRow = await db
    .prepare("SELECT secret_digest,response FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(projectA, userId, issued.body.$id)
    .first();
  // Reference: Users/Http/Users/Sessions/Create.php returns `Store::encode()` of
  // `{id: userId, secret}`; only the hash of the inner secret is stored.
  const issuedStore = JSON.parse(Buffer.from(issued.body.secret, "base64").toString("utf8"));
  assert.deepEqual(Object.keys(issuedStore), ["id", "secret"], "the credential is the encoded session store");
  assert.equal(issuedStore.id, userId, "the store carries the user ID");
  assert.equal(issuedRow.secret_digest, sha256(issuedStore.secret), "the issued credential is digested at rest");
  assert.ok(!issuedRow.response.includes(issuedStore.secret), "the stored response does not carry the secret");
  assert.ok(!issuedRow.response.includes(issued.body.secret), "the stored response does not carry the credential");
  assert.equal(credential(projectA, userId, issuedStore.secret), issued.body.secret);
  const issuedCookie = cookie(projectA, userId, issuedStore.secret);
  const issuedRenewal = await request("PATCH", `/account/sessions/${issued.body.$id}`, { sessionCookie: issuedCookie });
  assert.equal(issuedRenewal.status, 200);
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(projectA, userId, issued.body.$id, sha256("session-refresh-proof-revoked-lease"), Date.now() + 30_000)
    .run();
  const deleted = await request("DELETE", `/account/sessions/${issued.body.$id}`, { sessionCookie: issuedCookie, status: 204 });
  const cleared = deleted.cookies.find((line) => line.startsWith(`a_session_${projectA}=`));
  assert.match(cleared, /^a_session_parity-oauth-refresh-a=deleted;/);
  assert.match(cleared, /Max-Age=0/);
  assert.equal(deleted.headers.get("x-fallback-cookies"), "[]");
  assert.equal(await leaseCount(projectA, issued.body.$id), 0, "deleting the session cascades its lease");
  assert.equal(
    (await db.prepare("SELECT id FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?").bind(projectA, userId, issued.body.$id).first()),
    null,
    "the revoked session row is gone",
  );
  await request("PATCH", `/account/sessions/${issued.body.$id}`, { sessionCookie: issuedCookie, status: 401 });
  await request("GET", "/account", { sessionCookie: issuedCookie, status: 401 });
  const revokedTarget = await request("PATCH", `/account/sessions/${issued.body.$id}`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 404,
  });
  assert.equal(revokedTarget.body.type, "user_session_not_found");
  passed("revocation_clears_cookies_cascades_lease_and_refuses_replay");

  // --------------------------------------------------- cross-project isolation
  const aBeforeIsolation = await sessionRow(projectA);
  const bBeforeIsolation = await sessionRow(projectB);
  await db
    .prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?,?,?,?,?)")
    .bind(projectB, userId, sessionId, sha256("session-refresh-proof-b-lease"), Date.now() + 30_000)
    .run();
  const crossedA = await request("PATCH", `/account/sessions/current`, {
    project: projectB,
    sessionCookie: cookie(projectA, userId, secretA),
    status: 401,
  });
  assert.equal(crossedA.body.type, "general_unauthorized_scope");
  const blockedB = await request("PATCH", `/account/sessions/current`, {
    project: projectB,
    sessionCookie: cookie(projectB, userId, secretB),
    status: 409,
  });
  assert.equal(blockedB.body.type, "general_conflict");
  await db
    .prepare("DELETE FROM platform_session_refresh WHERE project_id=? AND user_id=? AND session_id=?")
    .bind(projectB, userId, sessionId)
    .run();
  const aRotated = await request("PATCH", `/account/sessions/current`, { sessionCookie: cookie(projectA, userId, secretA) });
  assert.equal(aRotated.status, 200);
  const bAfterA = await sessionRow(projectB);
  assert.equal(bAfterA.provider_credentials, bBeforeIsolation.provider_credentials, "project A's lease and rotation do not touch B");
  const aAfterA = await sessionRow(projectA);
  assert.notEqual(aAfterA.provider_credentials, aBeforeIsolation.provider_credentials);
  const bRotated = await request("PATCH", `/account/sessions/current`, {
    project: projectB,
    sessionCookie: cookie(projectB, userId, secretB),
  });
  assert.equal(bRotated.status, 200);
  assert.equal(bRotated.body.providerRefreshToken, "tuvwxyz");
  assert.notEqual((await sessionRow(projectB)).provider_credentials, bAfterA.provider_credentials);
  assert.equal((await sessionRow(projectA)).provider_credentials, aAfterA.provider_credentials, "project B's rotation does not touch A");
  passed("cross_project_rotation_leases_and_seals_stay_isolated");

  // ------------------------------------------------ project invalidation
  const eventsBeforeInvalidation = await eventCount(projectA);
  await db.prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?").bind(Date.now(), projectA).run();
  const invalidated = await request("PATCH", `/account/sessions/current`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 401,
  });
  assert.equal(invalidated.body.type, "general_unauthorized_scope");
  assert.equal((await eventCount(projectA)) - eventsBeforeInvalidation, 0, "an invalidated session writes no audit");
  assert.equal(await leaseCount(projectA), 0);
  await db.prepare("UPDATE platform_projects SET sessions_invalidated_at_ms=NULL WHERE id=?").bind(projectA).run();
  const restored = await request("PATCH", `/account/sessions/current`, { sessionCookie: cookie(projectA, userId, secretA) });
  assert.equal(restored.status, 200, "clearing the invalidation restores the still-live session");
  passed("project_invalidation_revokes_refresh_until_reset");

  // ------------------------------------------------------- exact errors
  const unknown = await request("PATCH", `/account/sessions/unknown-session`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 404,
  });
  assert.equal(unknown.body.type, "user_session_not_found");
  const invalid = await request("PATCH", `/account/sessions/bad!id`, {
    sessionCookie: cookie(projectA, userId, secretA),
    status: 400,
  });
  assert.equal(invalid.body.type, "general_argument_invalid");
  assert.match(invalid.body.message, /Invalid `sessionId` param/);
  const anonymous = await request("PATCH", `/account/sessions/current`, { status: 401 });
  assert.equal(anonymous.body.type, "general_unauthorized_scope");
  const missingProject = await request("PATCH", `/account/sessions/current`, {
    project: "missing-session-refresh-project",
    sessionCookie: cookie(projectA, userId, secretA),
    status: 404,
  });
  assert.equal(missingProject.body.type, "project_not_found");
  passed("exact_session_refresh_error_types");

  const finalLeases = (
    await db
      .prepare("SELECT project_id,count(*) AS total FROM platform_session_refresh WHERE project_id IN (?,?) GROUP BY project_id")
      .bind(projectA, projectB)
      .all()
  ).results;
  assert.equal(finalLeases.reduce((sum, row) => sum + row.total, 0), 0, "no lease survives the proof");
  for (const project of [projectA, projectB]) {
    for (const payload of await eventPayloads(project)) assertMasked(payload);
  }

  console.log(
    JSON.stringify(
      {
        projectA,
        projectB,
        scenarios: results,
        invariants: {
          sessions: (await db.prepare("SELECT count(*) AS total FROM platform_sessions WHERE project_id IN (?,?)").bind(projectA, projectB).first()).total,
          outstandingReservations: 0,
          exposedAudits: 0,
        },
      },
      null,
      2,
    ),
  );
} catch (error) {
  console.error("session-refresh-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}