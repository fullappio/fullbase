// Usage:
//   node crates/fullboard/migration/fixtures/passkey-device-proof.mjs \
//     crates/fullboard/worker/build /tmp/passkey-device-proof-state \
//     target/debug/fullboard-migration
//
// The proof imports two isolated passkey projects, seeds local users, and drives the worker
// bundle with Miniflare. It builds real ES256 WebAuthn credentials with Web Crypto, then covers:
//   - registration options, abandoned-restart handle consistency, verification and storage;
//   - assertion signing, one-time challenge consumption, token exchange into a two-factor session;
//   - wrong origin, wrong RP ID, counter regression and equal-counter refusal;
//   - passkey list/get/rename/delete, including pending deletion and cross-user/cross-project denial;
//   - device create/get, credential rotation, two-account attach, switch revocation and delete revocation;
//   - device cross-user and cross-project denial.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node passkey-device-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const PROJECT_A = "passkey-device-proof-a";
const PROJECT_B = "passkey-device-proof-b";
const ORIGIN = "http://localhost:8030";
const RP_ID = "localhost";
const opensslKey = "passkey-device-proof-openssl-key";
const results = [];
const passed = (scenario) => {
  results.push({ id: "passkey-device-proof:" + scenario, status: "passed" });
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
    queueProducers: { EVENTS: "passkey-device-proof-events" },
    queueConsumers: { "passkey-device-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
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

const sha256 = (value) => createHash("sha256").update(value).digest();
const stamp = "2026-01-01T00:00:00.000Z";
const password = "Local-Proof-Pass-741";
let db;

function iso(ms = Date.now()) {
  return new Date(ms).toISOString();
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

function cookiesOf(headers) {
  const values =
    typeof headers.getSetCookie === "function" ? headers.getSetCookie() : [headers.get("set-cookie")].filter(Boolean);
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

function fallbackOf(headers) {
  const raw = headers.get("x-fallback-cookies");
  if (!raw) return {};
  const parsed = JSON.parse(raw);
  return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
}

async function request(
  method,
  path,
  { project = PROJECT_A, cookie, device, apiKey, origin = ORIGIN, json, status = 200 } = {},
) {
  const headers = { "x-appwrite-project": project, origin };
  if (cookie) headers.cookie = cookie;
  if (device) headers["x-appwrite-device"] = device;
  if (apiKey) headers["x-appwrite-key"] = apiKey;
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

async function addUser(project, id, { name = id, email = "" } = {}) {
  const profile = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name,
    registration: stamp,
    status: true,
    labels: [],
    passwordUpdate: stamp,
    email,
    phone: "",
    emailVerification: true,
    phoneVerification: false,
    mfa: false,
    prefs: {},
    targets: [],
    accessedAt: stamp,
    impersonator: false,
  };
  const hash = createHash("md5").update(password).digest("hex");
  await db
    .prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile," +
        "membership_roles,email,password_hash,password_algorithm,password_options,password_changed_at_ms,password_history) " +
        "VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(project, id, 1, 0, 1, "{}", JSON.stringify(profile), "[]", email, hash, "md5", "{}", Date.now() - 3_600_000, "[]")
    .run();
  return profile;
}

async function login(email, { project = PROJECT_A, device } = {}) {
  const response = await request("POST", "/account/sessions/email", { project, device, json: { email, password }, status: 201 });
  const jar = cookiesOf(response.headers);
  const fallback = fallbackOf(response.headers);
  const sessionValue = jar[`a_session_${project}`] ?? fallback[`a_session_${project}`];
  assert.ok(sessionValue, "email sign-in returns a session credential");
  return {
    body: response.body,
    session: { id: response.body.$id, cookie: `a_session_${project}=${sessionValue}` },
    device: fallback[`a_device_${project}`] ?? jar[`a_device_${project}`],
  };
}

// Minimal definite-length CBOR for the WebAuthn structures built below.
function head(major, value) {
  if (value < 24) return Buffer.from([(major << 5) | value]);
  if (value < 0x100) return Buffer.from([(major << 5) | 24, value]);
  if (value < 0x10000) {
    const bytes = Buffer.alloc(3);
    bytes[0] = (major << 5) | 25;
    bytes.writeUInt16BE(value, 1);
    return bytes;
  }
  const bytes = Buffer.alloc(5);
  bytes[0] = (major << 5) | 26;
  bytes.writeUInt32BE(value, 1);
  return bytes;
}

function cbor(value) {
  if (Buffer.isBuffer(value)) return Buffer.concat([head(2, value.length), value]);
  if (typeof value === "string") {
    const bytes = Buffer.from(value);
    return Buffer.concat([head(3, bytes.length), bytes]);
  }
  if (typeof value === "number" && Number.isInteger(value)) {
    return value >= 0 ? head(0, value) : head(1, -1 - value);
  }
  if (Array.isArray(value)) return Buffer.concat([head(4, value.length), ...value.map(cbor)]);
  if (value && value.map) return cborMap(value.map);
  throw new Error("unsupported CBOR value");
}

function cborMap(entries) {
  return Buffer.concat([head(5, entries.length), ...entries.flatMap(([key, value]) => [cbor(key), cbor(value)])]);
}

const b64 = (value) => Buffer.from(value).toString("base64url");
const u16 = (value) => {
  const bytes = Buffer.alloc(2);
  bytes.writeUInt16BE(value);
  return bytes;
};
const u32 = (value) => {
  const bytes = Buffer.alloc(4);
  bytes.writeUInt32BE(value);
  return bytes;
};

const { privateKey: signingKey, publicKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
const verifyingKey = publicKey.export({ format: "jwk" });
const credentialId = sha256("passkey-device-proof-credential");
const coseKey = cborMap([
  [1, 2],
  [3, -7],
  [-1, 1],
  [-2, Buffer.from(verifyingKey.x, "base64url")],
  [-3, Buffer.from(verifyingKey.y, "base64url")],
]);

function authenticatorData({ rpId = RP_ID, flags, counter, attested = false, id = credentialId } = {}) {
  const parts = [sha256(rpId), Buffer.from([flags]), u32(counter)];
  if (attested) parts.push(Buffer.alloc(16), u16(id.length), id, coseKey);
  return Buffer.concat(parts);
}

function clientData(type, challenge, origin = ORIGIN, extra = {}) {
  return Buffer.from(JSON.stringify({ type, challenge, origin, crossOrigin: false, ...extra }));
}

function registrationCredential(challenge, { origin = ORIGIN, rpId = RP_ID, counter = 0, flags = 0x45 } = {}) {
  const client = clientData("webauthn.create", challenge, origin);
  const authData = authenticatorData({ rpId, flags, counter, attested: true });
  const attestation = cborMap([
    ["fmt", "none"],
    ["attStmt", { map: [] }],
    ["authData", authData],
  ]);
  return {
    id: b64(credentialId),
    rawId: b64(credentialId),
    type: "public-key",
    authenticatorAttachment: "platform",
    response: { clientDataJSON: b64(client), attestationObject: b64(attestation), transports: ["internal"] },
  };
}

function assertionCredential(
  challenge,
  userHandle,
  { origin = ORIGIN, rpId = RP_ID, counter = 1, flags = 0x05, id = credentialId } = {},
) {
  const client = clientData("webauthn.get", challenge, origin);
  const authData = authenticatorData({ rpId, flags, counter, id });
  const signature = sign("sha256", Buffer.concat([authData, sha256(client)]), signingKey);
  return {
    id: b64(id),
    rawId: b64(id),
    type: "public-key",
    response: {
      clientDataJSON: b64(client),
      authenticatorData: b64(authData),
      signature: b64(signature),
      userHandle,
    },
  };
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
    .filter((name) => name.endsWith(".sql") && name <= "0100_")
    .sort()) {
    try {
      local.exec(readFileSync(resolve(migrations, migration), "utf8"));
    } catch (error) {
      throw new Error(`${migration}: ${error}`);
    }
  }
  local.exec(
    execFileSync(importer, ["projects-sql"], {
      input: readFileSync(resolve(here, "passkey-device-projects.jsonl")),
      env: {
        ...process.env,
        _APP_OPENSSL_KEY_V1: opensslKey,
        _APP_OPENSSL_KEY_CURRENT: "1",
        _APP_OPENSSL_KEY_OLDEST: "1",
      },
      maxBuffer: 8 * 1024 * 1024,
    }).toString(),
  );
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  for (const project of [PROJECT_A, PROJECT_B]) {
    await db
      .prepare("UPDATE platform_projects SET platform_hosts=? WHERE id=?")
      .bind(JSON.stringify(["localhost", "127.0.0.1"]), project)
      .run();
  }

  await addUser(PROJECT_A, "proof-owner", { name: "Proof Owner", email: "owner@proof.test" });
  await addUser(PROJECT_A, "proof-other", { name: "Proof Other", email: "other@proof.test" });
  await addUser(PROJECT_A, "proof-device-one", { name: "Device One", email: "device-one@proof.test" });
  await addUser(PROJECT_A, "proof-device-two", { name: "Device Two", email: "device-two@proof.test" });
  await addUser(PROJECT_A, "proof-device-three", { name: "Device Three", email: "device-three@proof.test" });
  await addUser(PROJECT_A, "proof-device-four", { name: "Device Four", email: "device-four@proof.test" });
  await addUser(PROJECT_B, "proof-tenant", { name: "Proof Tenant", email: "tenant@proof.test" });
  const owner = await login("owner@proof.test");
  const other = await login("other@proof.test");
  const tenant = await login("tenant@proof.test", { project: PROJECT_B });

  // Registration: the first ceremony is abandoned; the restart must issue options, challenge and record
  // under the same user handle, otherwise the credential can never assert the stored handle.
  const first = await request("POST", "/account/passkeys", {
    cookie: owner.session.cookie,
    json: { passkeyId: "proof-passkey", name: "Proof Passkey" },
    status: 201,
  });
  assert.equal(first.body.publicKey.rp.id, RP_ID);
  assert.equal(first.body.publicKey.authenticatorSelection.userVerification, "required");
  assert.equal(first.body.publicKey.timeout, 300000);
  const abandonedHandle = first.body.publicKey.user.id;
  const restarted = await request("POST", "/account/passkeys", {
    cookie: owner.session.cookie,
    json: { passkeyId: "proof-passkey", name: "Proof Passkey" },
    status: 201,
  });
  const handle = restarted.body.publicKey.user.id;
  assert.notEqual(handle, abandonedHandle, "a restarted registration hands out a new handle");
  const verified = await request("PUT", "/account/passkeys/proof-passkey/verification", {
    cookie: owner.session.cookie,
    json: { credential: registrationCredential(restarted.body.publicKey.challenge) },
    status: 200,
  });
  assert.equal(verified.body.$id, "proof-passkey");
  assert.equal(verified.body.name, "Proof Passkey");
  assert.equal(verified.body.accessedAt, "");
  const stored = await db
    .prepare("SELECT verified,credential_digest,challenge_id,relying_party,document FROM platform_passkeys WHERE project_id=? AND id=?")
    .bind(PROJECT_A, "proof-passkey")
    .first();
  assert.equal(stored.verified, 1);
  assert.equal(stored.credential_digest, sha256(credentialId).toString("hex"));
  assert.equal(stored.challenge_id, null);
  assert.equal(stored.relying_party, RP_ID);
  assert.ok(!stored.document.includes("publicKeyCredentialId"), "verification material stays sealed on disk");
  passed("registration_restart_and_verification");

  // The stored record answers with the handle the options handed out.
  const list = await request("GET", "/account/passkeys", { cookie: owner.session.cookie });
  assert.equal(list.body.total, 1);
  assert.equal(list.body.passkeys[0].$id, "proof-passkey");
  assert.equal(await db.prepare("SELECT count(*) AS total FROM platform_passkey_handles WHERE project_id=? AND user_id=? AND handle=?")
    .bind(PROJECT_A, "proof-owner", handle)
    .first()
    .then((row) => row.total), 1);
  const fetched = await request("GET", "/account/passkeys/proof-passkey", { cookie: owner.session.cookie });
  assert.equal(fetched.body.name, "Proof Passkey");
  const renamed = await request("PATCH", "/account/passkeys/proof-passkey", {
    cookie: owner.session.cookie,
    json: { name: "Renamed Proof Passkey" },
  });
  assert.equal(renamed.body.name, "Renamed Proof Passkey");
  await request("PATCH", "/account/passkeys/proof-passkey", {
    cookie: owner.session.cookie,
    json: { name: "" },
    status: 400,
  });
  passed("passkey_list_get_and_rename");

  // User A's passkey is invisible to another user and to another project.
  await request("GET", "/account/passkeys/proof-passkey", { cookie: other.session.cookie, status: 404 });
  await request("PATCH", "/account/passkeys/proof-passkey", {
    cookie: other.session.cookie,
    json: { name: "Stolen" },
    status: 404,
  });
  await request("DELETE", "/account/passkeys/proof-passkey", { cookie: other.session.cookie, status: 404 });
  await request("GET", "/account/passkeys/proof-passkey", { project: PROJECT_B, cookie: tenant.session.cookie, status: 404 });
  const foreignChallenge = await request("POST", "/account/tokens/passkey", { project: PROJECT_B, status: 201 });
  await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: foreignChallenge.body.$id,
      credential: assertionCredential(foreignChallenge.body.publicKey.challenge, handle, { counter: 1 }),
    },
    status: 401,
  });
  passed("passkey_cross_user_and_cross_project_denial");

  const authChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  assert.equal(authChallenge.body.passkeyId, "");
  assert.equal(authChallenge.body.publicKey.rpId, RP_ID);
  const signedIn = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: authChallenge.body.$id,
      credential: assertionCredential(authChallenge.body.publicKey.challenge, handle, { counter: 1 }),
    },
    status: 201,
  });
  assert.equal(signedIn.body.userId, "proof-owner");
  assert.ok(signedIn.body.secret, "a verified assertion hands back a one-time token");
  const exchanged = await request("POST", "/account/sessions/token", {
    json: { userId: "proof-owner", secret: signedIn.body.secret },
    status: 201,
  });
  assert.equal(exchanged.body.userId, "proof-owner");
  assert.deepEqual(exchanged.body.factors, ["passkey", "userVerification"]);
  const exchangedValue = cookiesOf(exchanged.headers)[`a_session_${PROJECT_A}`];
  assert.ok(exchangedValue, "the token exchanges for a session");
  const exchangedCookie = `a_session_${PROJECT_A}=${exchangedValue}`;
  const account = await request("GET", "/account", { cookie: exchangedCookie });
  assert.equal(account.body.$id, "proof-owner");
  passed("assertion_token_and_two_factor_session");

  // A consumed challenge cannot be replayed, even with a valid credential.
  await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: authChallenge.body.$id,
      credential: assertionCredential(authChallenge.body.publicKey.challenge, handle, { counter: 2 }),
    },
    status: 401,
  });
  passed("assertion_challenge_replay_refused");

  // Origins and relying party IDs are checked before a token is issued.
  const wrongOriginChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const wrongOrigin = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: wrongOriginChallenge.body.$id,
      credential: assertionCredential(wrongOriginChallenge.body.publicKey.challenge, handle, {
        origin: "http://other.localhost:8030",
        counter: 1,
      }),
    },
    status: 401,
  });
  assert.equal(wrongOrigin.body.type, "user_passkey_invalid");
  const wrongRpChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const wrongRp = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: wrongRpChallenge.body.$id,
      credential: assertionCredential(wrongRpChallenge.body.publicKey.challenge, handle, {
        rpId: "other.example",
        counter: 1,
      }),
    },
    status: 401,
  });
  assert.equal(wrongRp.body.type, "user_passkey_invalid");
  const noUvChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const noUv = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: noUvChallenge.body.$id,
      credential: assertionCredential(noUvChallenge.body.publicKey.challenge, handle, { counter: 1, flags: 0x01 }),
    },
    status: 401,
  });
  assert.equal(noUv.body.type, "user_passkey_invalid");
  const backupChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const backupChanged = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: backupChallenge.body.$id,
      credential: assertionCredential(backupChallenge.body.publicKey.challenge, handle, { counter: 1, flags: 0x1d }),
    },
    status: 401,
  });
  assert.equal(backupChanged.body.type, "user_passkey_invalid");
  const expiredChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  await db
    .prepare("UPDATE platform_passkey_challenges SET expires_at_ms=? WHERE project_id=? AND id=?")
    .bind(Date.now() - 1_000, PROJECT_A, expiredChallenge.body.$id)
    .run();
  const expired = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: expiredChallenge.body.$id,
      credential: assertionCredential(expiredChallenge.body.publicKey.challenge, handle, { counter: 1 }),
    },
    status: 401,
  });
  assert.equal(expired.body.type, "user_invalid_token");
  passed("assertion_wrong_origin_rp_uv_backup_and_expiry_refused");

  // A counter equal to or below the stored one is a replay: only a strictly greater value is accepted.
  const equalCounterChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const equalCounter = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: equalCounterChallenge.body.$id,
      credential: assertionCredential(equalCounterChallenge.body.publicKey.challenge, handle, { counter: 1 }),
    },
    status: 401,
  });
  assert.equal(equalCounter.body.type, "user_passkey_invalid");
  const advancedChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: advancedChallenge.body.$id,
      credential: assertionCredential(advancedChallenge.body.publicKey.challenge, handle, { counter: 2 }),
    },
    status: 201,
  });
  const regressedChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const regressed = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: regressedChallenge.body.$id,
      credential: assertionCredential(regressedChallenge.body.publicKey.challenge, handle, { counter: 1 }),
    },
    status: 401,
  });
  assert.equal(regressed.body.type, "user_passkey_invalid");
  passed("counter_must_increase");

  // Registration challenges are single-use too.
  const pending = await request("POST", "/account/passkeys", {
    cookie: owner.session.cookie,
    json: { passkeyId: "discarded-passkey", name: "Discarded" },
    status: 201,
  });
  await request("PUT", "/account/passkeys/proof-passkey/verification", {
    cookie: owner.session.cookie,
    json: { credential: registrationCredential(pending.body.publicKey.challenge) },
    status: 404,
  });
  await request("PUT", "/account/passkeys/discarded-passkey/verification", {
    cookie: owner.session.cookie,
    json: { credential: registrationCredential(pending.body.publicKey.challenge, { origin: "http://other.localhost:8030" }) },
    status: 401,
  });
  const consumed = await request("PUT", "/account/passkeys/discarded-passkey/verification", {
    cookie: owner.session.cookie,
    json: { credential: registrationCredential(pending.body.publicKey.challenge) },
    status: 401,
  });
  assert.equal(consumed.body.type, "user_invalid_token");
  await request("DELETE", "/account/passkeys/discarded-passkey", { cookie: owner.session.cookie, status: 204 });
  const duplicate = await request("POST", "/account/passkeys", {
    cookie: owner.session.cookie,
    json: { passkeyId: "duplicate-passkey", name: "Duplicate" },
    status: 201,
  });
  const duplicated = await request("PUT", "/account/passkeys/duplicate-passkey/verification", {
    cookie: owner.session.cookie,
    json: { credential: registrationCredential(duplicate.body.publicKey.challenge) },
    status: 409,
  });
  assert.equal(duplicated.body.type, "user_passkey_already_exists");
  await request("DELETE", "/account/passkeys/duplicate-passkey", { cookie: owner.session.cookie, status: 204 });
  await request("DELETE", "/account/passkeys/proof-passkey", { cookie: owner.session.cookie, status: 204 });
  const deletedChallenge = await request("POST", "/account/tokens/passkey", { status: 201 });
  const deletedKey = await request("PUT", "/account/tokens/passkey", {
    json: {
      challengeId: deletedChallenge.body.$id,
      credential: assertionCredential(deletedChallenge.body.publicKey.challenge, handle, { counter: 3 }),
    },
    status: 401,
  });
  assert.equal(deletedKey.body.type, "user_passkey_invalid");
  await request("GET", "/account/passkeys/proof-passkey", { cookie: owner.session.cookie, status: 404 });
  passed("registration_origin_and_replay_refused");

  // Device lifecycle: create, rotate on sign-in, hold two accounts, switch, revoke.
  const adopter = await login("device-three@proof.test");
  const adopted = await request("POST", "/account/devices", { cookie: adopter.session.cookie, status: 201 });
  assert.equal(adopted.body.activeSessionId, adopter.session.id);
  assert.equal(adopted.body.sessions.length, 1);
  assert.equal(adopted.body.sessions[0].userId, "proof-device-three");
  const adoptedDevice = fallbackOf(adopted.headers)[`a_device_${PROJECT_A}`];
  await request("DELETE", "/account/devices/current", { device: adoptedDevice, status: 204 });
  await request("GET", "/account", { cookie: adopter.session.cookie, status: 401 });
  passed("device_adopts_proven_session");

  // A project key does not authenticate the cookie beside it, but the cookie still proves the session.
  const keyAdopter = await login("device-four@proof.test");
  const keyDevice = await request("POST", "/account/devices", {
    apiKey: "standard_passkey_device_proof_key",
    cookie: keyAdopter.session.cookie,
    status: 201,
  });
  assert.equal(keyDevice.body.activeSessionId, keyAdopter.session.id);
  assert.equal(keyDevice.body.sessions.length, 1);
  assert.equal(keyDevice.body.sessions[0].userId, "proof-device-four");
  assert.ok(keyDevice.body.secret, "a key request receives the device secret");
  await request("DELETE", "/account/devices/current", { device: keyDevice.body.secret, status: 204 });
  passed("device_key_adopts_proven_session");

  const guestDevice = await request("POST", "/account/devices", { status: 201 });
  assert.deepEqual(guestDevice.body.sessions, []);
  assert.equal(guestDevice.body.secret, "");
  const deviceOne = fallbackOf(guestDevice.headers)[`a_device_${PROJECT_A}`] ?? cookiesOf(guestDevice.headers)[`a_device_${PROJECT_A}`];
  assert.ok(deviceOne, "device create issues a device credential");
  const deviceView = await request("GET", "/account/devices/current", { device: deviceOne });
  assert.equal(deviceView.body.$id, guestDevice.body.$id);
  await request("GET", "/account", { device: deviceOne, status: 401 });
  const idempotent = await request("POST", "/account/devices", { device: deviceOne, status: 201 });
  assert.equal(idempotent.body.$id, guestDevice.body.$id);
  passed("device_create_get_and_idempotence");

  const one = await login("device-one@proof.test", { device: deviceOne });
  assert.ok(one.device, "sign-in rotates the device credential");
  assert.notEqual(one.device, deviceOne);
  await request("GET", "/account/devices/current", { device: deviceOne, status: 404 });
  const two = await login("device-two@proof.test", { device: one.device });
  const attached = await request("GET", "/account/devices/current", { device: two.device });
  assert.equal(attached.body.sessions.length, 2);
  assert.equal(attached.body.activeSessionId, two.session.id);
  assert.deepEqual(
    attached.body.sessions.map((session) => session.userId),
    ["proof-device-one", "proof-device-two"],
  );
  passed("device_rotation_and_two_accounts");

  const outsider = await login("other@proof.test");
  await request("PATCH", "/account/devices/current/session", {
    device: two.device,
    json: { sessionId: outsider.session.id },
    status: 404,
  });
  const switched = await request("PATCH", "/account/devices/current/session", {
    device: two.device,
    json: { sessionId: one.session.id },
  });
  assert.equal(switched.body.userId, "proof-device-one");
  const switchedValue = cookiesOf(switched.headers)[`a_session_${PROJECT_A}`];
  assert.ok(switchedValue, "account switch issues the rotated session cookie");
  const switchedCookie = `a_session_${PROJECT_A}=${switchedValue}`;
  await request("GET", "/account", { cookie: one.session.cookie, status: 401 });
  const rebound = await request("GET", "/account", { cookie: switchedCookie });
  assert.equal(rebound.body.$id, "proof-device-one");
  await request("GET", "/account/devices/current", { project: PROJECT_B, device: two.device, status: 404 });
  passed("device_switch_rotation_and_cross_user_isolation");

  const deleted = await request("DELETE", "/account/devices/current", { device: two.device, status: 204 });
  assert.equal(deleted.body, null);
  await request("GET", "/account", { cookie: switchedCookie, status: 401 });
  await request("GET", "/account", { cookie: two.session.cookie, status: 401 });
  await request("GET", "/account/devices/current", { device: two.device, status: 404 });
  await request("DELETE", "/account/devices/current", { device: two.device, status: 404 });
  passed("device_delete_revokes_sessions");

  console.log(JSON.stringify({ projects: [PROJECT_A, PROJECT_B], scenarios: results }, null, 2));
} catch (error) {
  console.error("passkey-device-proof failed:", error);
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}