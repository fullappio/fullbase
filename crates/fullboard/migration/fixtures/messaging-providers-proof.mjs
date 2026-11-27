// Provider and topic proof.
//
// Run after building the Worker, with a fresh persistence directory:
//
//   node crates/fullboard/migration/fixtures/messaging-providers-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-messaging-providers-state
//
// The proof applies every D1 migration itself, seeds two projects and their
// keys, then drives the Worker bundle with Miniflare. It covers:
//   - every provider create/update/get/delete route and its secret masking;
//   - provider settings, enabled readiness, type checks and duplicate IDs;
//   - provider list filters, search, total and cursor pagination;
//   - project isolation between two projects sharing provider/topic IDs;
//   - the development-only provider test send through a local mock endpoint,
//     including permanent and transient provider failures;
//   - topic and subscriber lifecycle, counts, pagination and cascade deletion;
//   - audit payloads and sealed credentials never holding plaintext secrets.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node messaging-providers-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const project = "parity-provider-proof-a";
const other = "parity-provider-proof-b";
const key = "standard_synthetic_provider_proof_a";
const otherKey = "standard_synthetic_provider_proof_b";
const readonlyKey = "standard_synthetic_provider_proof_readonly";
const writeonlyKey = "standard_synthetic_provider_proof_writeonly";
const stamp = "2026-01-01T00:00:00.000+00:00";
const fixtureOrigin = "http://127.0.0.1:18080";
const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("ok", scenario);
};

const requests = [];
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
    queueProducers: { EVENTS: "messaging-providers-events" },
    queueConsumers: { "messaging-providers-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-messaging-provider-proof-key",
      _APP_MESSAGING_PROVIDER_TEST: "enabled",
      APP_MESSAGING_DELIVERY_FIXTURE_ORIGIN: fixtureOrigin,
      AUTH_EMAIL_FROM: "proof@localhost.test",
    },
    async outboundService(request) {
      const body = request.method === "GET" ? "" : await request.text();
      requests.push({
        url: request.url,
        method: request.method,
        headers: Object.fromEntries(request.headers.entries()),
        body,
      });
      const path = new URL(request.url).pathname;
      if (path === "/mock-provider") {
        return Response.json({ accepted: true });
      }
      if (path === "/mock-provider-permanent") {
        return Response.json({ message: "mock permanent refusal" }, { status: 422 });
      }
      if (path === "/mock-provider-transient") {
        return Response.json({ message: "mock transient refusal" }, { status: 503 });
      }
      if (path.includes("/api.resend.com/emails")) {
        return Response.json({ id: "resend-message" });
      }
      if (path.includes("/api.twilio.com/")) {
        return Response.json({ sid: "SM-synthetic", status: "queued" }, { status: 201 });
      }
      return Response.json({ message: "unexpected outbound request" }, { status: 404 });
    },
  }),
);

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const digest = sha256(key);
const otherDigest = sha256(otherKey);
const readonlyDigest = sha256(readonlyKey);
const writeonlyDigest = sha256(writeonlyKey);

// D1's `exec` keeps a single quote state across comments; fold multiline
// statements the same way the mock-routes proof does.
function foldSql(sql) {
  let folded = "";
  let quote = "";
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote !== "") {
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
      while (index < sql.length && sql[index] !== "\n") index += 1;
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

async function api(projectId, secret, method, path, { json, status = 200, headers = {} } = {}) {
  const init = {
    method,
    headers: { "x-appwrite-project": projectId, "x-appwrite-key": secret, ...headers },
  };
  if (json !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, init);
  const text = await response.text();
  const body = text === "" ? null : JSON.parse(text);
  assert.equal(response.status, status, `${method} ${path}: ${text}`);
  return body;
}

const target = (id, providerType, identifier, userId) => ({
  $id: id,
  $createdAt: stamp,
  $updatedAt: stamp,
  name: "",
  userId,
  providerId: "",
  providerType,
  identifier,
  expired: false,
});

const profile = (id, targets) => ({
  $id: id,
  $createdAt: stamp,
  $updatedAt: stamp,
  name: id,
  registration: stamp,
  status: true,
  labels: [],
  passwordUpdate: "",
  email: "",
  phone: "",
  emailVerification: true,
  phoneVerification: false,
  mfa: false,
  prefs: {},
  targets,
  accessedAt: stamp,
  impersonator: false,
});

const secretKeys = [
  "apiKey",
  "apiSecret",
  "authKey",
  "authToken",
  "password",
  "secretKey",
  "serviceAccountJSON",
];

const knownSecrets = [
  "synthetic-apns-auth-key",
  "synthetic-apns-rotated",
  "synthetic-bird-email-key",
  "synthetic-bird-sms-key",
  "synthetic-fcm-private-key",
  "synthetic-fcm-rotated",
  "synthetic-mailgun-key",
  "synthetic-mailgun-rotated",
  "synthetic-msg91-key",
  "synthetic-resend-key",
  "synthetic-sendgrid-key",
  "synthetic-ses-secret",
  "synthetic-smtp-password",
  "synthetic-telesign-key",
  "synthetic-textmagic-key",
  "synthetic-twilio-token",
  "synthetic-twilio-rotated",
  "synthetic-vonage-secret",
];

function assertMasked(value, secrets, where) {
  const seen = [];
  const walk = (node, path) => {
    if (Array.isArray(node)) {
      node.forEach((entry, index) => walk(entry, `${path}[${index}]`));
      return;
    }
    if (node === null || typeof node !== "object") {
      if (typeof node === "string") {
        for (const secret of secrets) {
          assert.ok(!node.includes(secret), `${where} leaked ${secret} at ${path}`);
        }
      }
      return;
    }
    for (const [name, child] of Object.entries(node)) {
      seen.push(name);
      assert.ok(!secretKeys.includes(name), `${where} returned secret field ${path}.${name}`);
      walk(child, `${path}.${name}`);
    }
  };
  walk(value, "$");
}

const serviceAccount = (name) => ({
  type: "service_account",
  project_id: "synthetic-project",
  private_key: `-----BEGIN PRIVATE KEY-----\n${name}\n-----END PRIVATE KEY-----\n`,
  client_email: "fixture@example.test",
  token_uri: "https://oauth2.example.test/token",
});

const providers = [
  {
    kind: "apns",
    id: "proof-apns",
    body: {
      authKey: "synthetic-apns-auth-key",
      authKeyId: "KEY01",
      teamId: "TEAM01",
      bundleId: "com.example.proof",
      sandbox: true,
    },
    secrets: ["synthetic-apns-auth-key"],
  },
  {
    kind: "appwrite",
    id: "proof-appwrite",
    body: { qos: 1, expiry: 60 },
    secrets: [],
  },
  {
    kind: "bird-email",
    id: "proof-bird-email",
    body: { apiKey: "synthetic-bird-email-key", fromEmail: "bird@example.test", fromName: "Bird" },
    secrets: ["synthetic-bird-email-key"],
  },
  {
    kind: "bird-sms",
    id: "proof-bird-sms",
    body: { apiKey: "synthetic-bird-sms-key", from: "+16175551212" },
    secrets: ["synthetic-bird-sms-key"],
  },
  {
    kind: "fcm",
    id: "proof-fcm",
    body: { serviceAccountJSON: serviceAccount("synthetic-fcm-private-key") },
    secrets: ["synthetic-fcm-private-key"],
  },
  {
    kind: "mailgun",
    id: "proof-mailgun",
    body: {
      apiKey: "synthetic-mailgun-key",
      domain: "mg.example.test",
      isEuRegion: false,
      fromEmail: "mailgun@example.test",
    },
    secrets: ["synthetic-mailgun-key"],
  },
  {
    kind: "msg91",
    id: "proof-msg91",
    body: { templateId: "template-1", senderId: "SENDER", authKey: "synthetic-msg91-key" },
    secrets: ["synthetic-msg91-key"],
  },
  {
    kind: "resend",
    id: "proof-resend",
    body: { apiKey: "synthetic-resend-key", fromEmail: "resend@example.test" },
    secrets: ["synthetic-resend-key"],
  },
  {
    kind: "sendgrid",
    id: "proof-sendgrid",
    body: { apiKey: "synthetic-sendgrid-key", fromEmail: "sendgrid@example.test" },
    secrets: ["synthetic-sendgrid-key"],
  },
  {
    kind: "ses",
    id: "proof-ses",
    body: {
      accessKey: "synthetic-ses-access",
      secretKey: "synthetic-ses-secret",
      region: "us-east-1",
      fromEmail: "ses@example.test",
    },
    secrets: ["synthetic-ses-secret"],
  },
  {
    kind: "smtp",
    id: "proof-smtp",
    body: {
      host: "8.8.8.8:587",
      username: "smtp-user",
      password: "synthetic-smtp-password",
      encryption: "tls",
      fromEmail: "smtp@example.test",
    },
    secrets: ["synthetic-smtp-password"],
  },
  {
    kind: "telesign",
    id: "proof-telesign",
    body: { from: "+16175551212", customerId: "customer-1", apiKey: "synthetic-telesign-key" },
    secrets: ["synthetic-telesign-key"],
  },
  {
    kind: "textmagic",
    id: "proof-textmagic",
    body: { from: "+16175551212", username: "tm-user", apiKey: "synthetic-textmagic-key" },
    secrets: ["synthetic-textmagic-key"],
  },
  {
    kind: "twilio",
    id: "proof-twilio",
    body: {
      from: "+16175551212",
      accountSid: "ACsyntheticaccount",
      authToken: "synthetic-twilio-token",
    },
    secrets: ["synthetic-twilio-token"],
  },
  {
    kind: "vonage",
    id: "proof-vonage",
    body: { from: "+16175551212", apiKey: "synthetic-vonage-key", apiSecret: "synthetic-vonage-secret" },
    secrets: ["synthetic-vonage-secret"],
  },
];

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db);

  const userA = "member-a";
  const userB = "member-b";
  const targetsA = [
    target("member-a-email", "email", "member-a@example.test", userA),
    target("member-a-sms", "sms", "+16175550001", userA),
    target("member-a-push", "push", "push-token-a", userA),
  ];
  const targetsB = [target("member-b-email", "email", "member-b@example.test", userB)];

  await db.batch([
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(other),
    db.prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)").bind(
      project,
      digest,
      JSON.stringify([
        "providers.read",
        "providers.write",
        "topics.read",
        "topics.write",
        "subscribers.read",
        "subscribers.write",
      ]),
    ),
    db.prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)").bind(
      project,
      readonlyDigest,
      JSON.stringify(["providers.read"]),
    ),
    db.prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)").bind(
      project,
      writeonlyDigest,
      JSON.stringify(["providers.write"]),
    ),
    db.prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)").bind(
      other,
      otherDigest,
      JSON.stringify([
        "providers.read",
        "providers.write",
        "topics.read",
        "topics.write",
        "subscribers.read",
        "subscribers.write",
      ]),
    ),
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
    ).bind(project, userA, JSON.stringify(profile(userA, targetsA))),
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
    ).bind(other, userB, JSON.stringify(profile(userB, targetsB))),
  ]);

  const mockProvider = (id, sequence, channel, endpoint, extra = {}) =>
    db
      .prepare(
        "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,1,?,?,?)",
      )
      .bind(project, id, sequence, "mock", id, channel, JSON.stringify({ endpoint, ...extra }), stamp, stamp);
  await db.batch([
    mockProvider("mock-email", 100, "email", `${fixtureOrigin}/mock-provider`, { fromEmail: "mock@example.test" }),
    mockProvider("mock-sms", 101, "sms", `${fixtureOrigin}/mock-provider`, { from: "+16175551212" }),
    mockProvider("mock-permanent", 102, "email", `${fixtureOrigin}/mock-provider-permanent`, {
      fromEmail: "mock@example.test",
    }),
    mockProvider("mock-transient", 103, "email", `${fixtureOrigin}/mock-provider-transient`, {
      fromEmail: "mock@example.test",
    }),
    db
      .prepare(
        "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,1,'{}',?,?)",
      )
      .bind(other, "shared", 1, "apns", "Other APNS", "push", stamp, stamp),
  ]);

  // 1. Every provider create route returns the model with secrets masked.
  for (const entry of providers) {
    const body = await api(project, key, "POST", `/v1/messaging/providers/${entry.kind}`, {
      json: { providerId: entry.id, name: `Proof ${entry.kind}`, enabled: true, ...entry.body },
      status: 201,
    });
    assert.equal(body.$id, entry.id);
    assert.equal(body.provider, entry.kind.startsWith("bird-") ? "bird" : entry.kind);
    assert.equal(body.enabled, true, `${entry.kind} is ready`);
    assertMasked(body, entry.secrets, `${entry.kind} create`);
    pass(`create ${entry.kind} masks secrets`);

    const read = await api(project, key, "GET", `/v1/messaging/providers/${entry.id}`);
    assertMasked(read, entry.secrets, `${entry.kind} get`);
    assert.deepEqual(read.credentials, body.credentials, `${entry.kind} read keeps the same public fields`);
  }

  // 2. Provider settings and updates: name, options, rotations and a reset.
  const updated = await api(project, key, "PATCH", "/v1/messaging/providers/appwrite/proof-appwrite", {
    json: { name: "Proof Appwrite updated", qos: null, expiry: 7200 },
  });
  assert.equal(updated.name, "Proof Appwrite updated");
  assert.equal(updated.options.qos, null);
  assert.equal(updated.options.expiry, 7200);
  assertMasked(updated, [], "appwrite update");

  const apns = await api(project, key, "PATCH", "/v1/messaging/providers/apns/proof-apns", {
    json: { bundleId: "com.example.rotated", authKey: "synthetic-apns-rotated", sandbox: false },
  });
  assert.equal(apns.credentials.bundleId, "com.example.rotated");
  assert.equal(apns.credentials.authKeyId, "KEY01");
  assert.equal(apns.options.sandbox, false);
  assertMasked(apns, ["synthetic-apns-rotated"], "apns update");

  const fcm = await api(project, key, "PATCH", "/v1/messaging/providers/fcm/proof-fcm", {
    json: { serviceAccountJSON: serviceAccount("synthetic-fcm-rotated") },
  });
  assertMasked(fcm, ["synthetic-fcm-rotated"], "fcm update");

  const mailgun = await api(project, key, "PATCH", "/v1/messaging/providers/mailgun/proof-mailgun", {
    json: { isEuRegion: true, apiKey: "synthetic-mailgun-rotated", fromEmail: "mailgun2@example.test" },
  });
  assert.equal(mailgun.credentials.isEuRegion, true);
  assert.equal(mailgun.options.fromEmail, "mailgun2@example.test");
  assertMasked(mailgun, ["synthetic-mailgun-rotated"], "mailgun update");

  const smtp = await api(project, key, "PATCH", "/v1/messaging/providers/smtp/proof-smtp", {
    json: { host: "1.1.1.1:587", encryption: "none", fromEmail: "smtp2@example.test" },
  });
  assert.equal(smtp.options.encryption, "");
  assertMasked(smtp, ["synthetic-smtp-password"], "smtp update");

  const twilio = await api(project, key, "PATCH", "/v1/messaging/providers/twilio/proof-twilio", {
    json: { from: "+16175559999", authToken: "synthetic-twilio-rotated" },
  });
  assert.equal(twilio.options.from, "+16175559999");
  assertMasked(twilio, ["synthetic-twilio-rotated"], "twilio update");
  pass("provider options and credential rotations");

  // 3. Type checks, readiness, invalid settings and duplicate IDs.
  await api(project, key, "PATCH", "/v1/messaging/providers/bird-email/proof-bird-sms", {
    json: { name: "wrong channel" },
    status: 400,
  }).then((body) => assert.equal(body.type, "provider_incorrect_type"));
  await api(project, key, "PATCH", "/v1/messaging/providers/apns/proof-appwrite", {
    json: { name: "wrong provider" },
    status: 400,
  }).then((body) => assert.equal(body.type, "provider_incorrect_type"));
  pass("provider type validation");

  const incomplete = await api(project, key, "POST", "/v1/messaging/providers/apns", {
    json: { providerId: "proof-incomplete", name: "Incomplete", enabled: true },
    status: 201,
  });
  assert.equal(incomplete.enabled, false);
  await api(project, key, "PATCH", "/v1/messaging/providers/apns/proof-incomplete", {
    json: { enabled: true },
    status: 400,
  }).then((body) => assert.equal(body.type, "provider_missing_credentials"));
  pass("provider readiness");

  await api(project, key, "POST", "/v1/messaging/providers/fcm", {
    json: { providerId: "proof-bad-fcm", name: "Bad FCM", serviceAccountJSON: { type: "authorized_user" } },
    status: 400,
  });
  // Nullable(FCM) appends " or null", as the frozen reference answers it.
  await api(project, key, "POST", "/v1/messaging/providers/fcm", {
    json: { providerId: "proof-empty-fcm", name: "Empty FCM", serviceAccountJSON: {} },
    status: 400,
  }).then((body) =>
    assert.equal(
      body.message,
      "Invalid `serviceAccountJSON` param: FCM service account JSON must include a non-empty 'type' field, which identifies the credentials as a Google service account. or null",
    ),
  );
  await api(project, key, "PATCH", "/v1/messaging/providers/smtp/proof-smtp", {
    json: { host: "127.0.0.1:587" },
    status: 400,
  }).then((body) => assert.equal(body.type, "general_argument_invalid"));
  await api(project, key, "POST", "/v1/messaging/providers/appwrite", {
    json: { providerId: "proof-appwrite", name: "Duplicate" },
    status: 409,
  }).then((body) => assert.equal(body.type, "provider_already_exists"));
  pass("provider validation errors");

  // 4. Scopes and project isolation.
  await api(project, readonlyKey, "GET", "/v1/messaging/providers/proof-appwrite");
  await api(project, readonlyKey, "PATCH", "/v1/messaging/providers/appwrite/proof-appwrite", {
    json: { name: "denied" },
    status: 401,
  });
  await api(project, writeonlyKey, "GET", "/v1/messaging/providers/proof-appwrite", { status: 401 });
  pass("provider key scopes");

  await api(project, key, "POST", "/v1/messaging/providers/appwrite", {
    json: { providerId: "shared-id", name: "Shared A" },
    status: 201,
  });
  await api(other, otherKey, "POST", "/v1/messaging/providers/appwrite", {
    json: { providerId: "shared-id", name: "Shared B" },
    status: 201,
  });
  const sharedA = await api(project, key, "GET", "/v1/messaging/providers/shared-id");
  const sharedB = await api(other, otherKey, "GET", "/v1/messaging/providers/shared-id");
  assert.equal(sharedA.name, "Shared A");
  assert.equal(sharedB.name, "Shared B");
  const listA = await api(project, key, "GET", "/v1/messaging/providers?queries%5B%5D=%7B%22method%22%3A%22equal%22%2C%22attribute%22%3A%22name%22%2C%22values%22%3A%5B%22Shared%20B%22%5D%7D");
  assert.equal(listA.total, 0);
  await api(project, key, "DELETE", "/v1/messaging/providers/shared-id", { status: 204 });
  await api(project, key, "GET", "/v1/messaging/providers/shared-id", { status: 404 });
  assert.equal((await api(other, otherKey, "GET", "/v1/messaging/providers/shared-id")).name, "Shared B");
  const vonageSequence = (
    await db
      .prepare("SELECT sequence FROM platform_messaging_provider_catalog WHERE project_id=? AND id=?")
      .bind(project, "proof-vonage")
      .first()
  ).sequence;
  await api(project, key, "DELETE", "/v1/messaging/providers/proof-vonage", { status: 204 });
  await api(project, key, "GET", "/v1/messaging/providers/proof-vonage", { status: 404 });
  const recreatedVonage = await api(project, key, "POST", "/v1/messaging/providers/vonage", {
    json: {
      providerId: "proof-vonage",
      name: "Proof vonage recreated",
      enabled: true,
      from: "+16175551212",
      apiKey: "synthetic-vonage-key",
      apiSecret: "synthetic-vonage-secret",
    },
    status: 201,
  });
  assert.equal(recreatedVonage.$id, "proof-vonage");
  assertMasked(recreatedVonage, ["synthetic-vonage-secret"], "vonage recreation");
  const recreatedSequence = (
    await db
      .prepare("SELECT sequence FROM platform_messaging_provider_catalog WHERE project_id=? AND id=?")
      .bind(project, "proof-vonage")
      .first()
  ).sequence;
  assert.ok(recreatedSequence > vonageSequence, "provider recreation allocates a later sequence");
  pass("provider delete, recreation and sequence");

  // 5. List filters, search, total and cursor pagination.
  const firstPage = await api(
    project,
    key,
    "GET",
    `/v1/messaging/providers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "limit", values: [5] }),
    )}&queries%5B%5D=${encodeURIComponent(JSON.stringify({ method: "orderAsc", attribute: "name" }))}`,
  );
  assert.equal(firstPage.providers.length, 5);
  assert.ok(firstPage.total > 5);
  const last = firstPage.providers.at(-1).$id;
  const secondPage = await api(
    project,
    key,
    "GET",
    `/v1/messaging/providers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "limit", values: [5] }),
    )}&queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "orderAsc", attribute: "name" }),
    )}&queries%5B%5D=${encodeURIComponent(JSON.stringify({ method: "cursorAfter", values: [last] }))}`,
  );
  assert.equal(secondPage.providers.length, 5);
  assert.ok(secondPage.providers.every((entry) => entry.$id !== last));
  const noTotal = await api(project, key, "GET", "/v1/messaging/providers?search=Proof&total=false");
  assert.equal(noTotal.total, 0);
  assert.ok(noTotal.providers.length > 0);
  const birds = await api(
    project,
    key,
    "GET",
    `/v1/messaging/providers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "equal", attribute: "provider", values: ["bird"] }),
    )}`,
  );
  assert.equal(birds.total, 2);
  assert.deepEqual(
    birds.providers.map((entry) => entry.type).sort(),
    ["email", "sms"],
  );
  for (const entry of [...firstPage.providers, ...secondPage.providers, ...noTotal.providers, ...birds.providers]) {
    assertMasked(entry, knownSecrets, "provider list");
  }
  pass("provider list pagination, search and filters");

  // 6. The development-only test send against a local mock endpoint.
  const sent = await api(project, key, "POST", "/v1/messaging/providers/mock-email/test", {
    json: { to: "dest@example.test", subject: "Proof subject", content: "Proof content" },
    status: 204,
  });
  assert.equal(sent, null);
  const mockRequest = requests.findLast((entry) => entry.url === `${fixtureOrigin}/mock-provider`);
  assert.ok(mockRequest, "the mock endpoint received the test send");
  assert.equal(mockRequest.method, "POST");
  assert.deepEqual(JSON.parse(mockRequest.body), {
    to: "dest@example.test",
    subject: "Proof subject",
    content: "Proof content",
    provider: "mock",
    channel: "email",
  });
  assert.ok(!mockRequest.headers.authorization, "the mock test send carries no credentials");
  await api(project, key, "POST", "/v1/messaging/providers/mock-sms/test", {
    json: { to: "+16175550002", content: "SMS proof" },
    status: 204,
  });
  const smsRequest = requests.findLast((entry) => entry.url === `${fixtureOrigin}/mock-provider`);
  assert.equal(JSON.parse(smsRequest.body).channel, "sms");
  pass("provider test send to a local mock endpoint");

  await api(project, key, "POST", "/v1/messaging/providers/mock-permanent/test", {
    json: { to: "dest@example.test" },
    status: 400,
  }).then((body) => {
    assert.equal(body.type, "general_provider_failure");
    assert.match(body.message, /mock permanent refusal/);
  });
  await api(project, key, "POST", "/v1/messaging/providers/mock-transient/test", {
    json: { to: "dest@example.test" },
    status: 502,
  }).then((body) => {
    assert.equal(body.type, "general_provider_failure");
    assert.match(body.message, /mock transient refusal/);
  });
  await api(project, key, "POST", "/v1/messaging/providers/proof-appwrite/test", {
    json: { to: "dest@example.test" },
    status: 501,
  });
  await api(project, key, "POST", "/v1/messaging/providers/proof-incomplete/test", {
    json: { to: "dest@example.test" },
    status: 400,
  });
  pass("provider test send error mapping");

  // A real adapter shape through the loopback fixture: Resend and Twilio.
  requests.length = 0;
  await api(project, key, "POST", "/v1/messaging/providers/proof-resend/test", {
    json: { to: "dest@example.test", subject: "Resend proof", content: "Resend content" },
    status: 204,
  });
  const resendRequest = requests.findLast((entry) => entry.url.includes("/api.resend.com/emails"));
  assert.ok(resendRequest, "Resend adapter reached the mock endpoint");
  assert.equal(resendRequest.headers.authorization, "Bearer synthetic-resend-key");
  assert.deepEqual(JSON.parse(resendRequest.body), {
    from: "resend@example.test",
    to: ["dest@example.test"],
    subject: "Resend proof",
    text: "Resend content",
  });

  await api(project, key, "POST", "/v1/messaging/providers/proof-twilio/test", {
    json: { to: "+16175550003", content: "Twilio proof" },
    status: 204,
  });
  const twilioRequest = requests.findLast((entry) => entry.url.includes("/api.twilio.com/"));
  assert.ok(twilioRequest, "Twilio adapter reached the mock endpoint");
  assert.equal(
    twilioRequest.headers.authorization,
    "Basic " + Buffer.from("ACsyntheticaccount:synthetic-twilio-rotated").toString("base64"),
  );
  const twilioForm = new URLSearchParams(twilioRequest.body);
  assert.equal(twilioForm.get("Body"), "Twilio proof");
  assert.equal(twilioForm.get("From"), "+16175559999");
  assert.equal(twilioForm.get("To"), "+16175550003");
  pass("provider adapters use fetch with provider request shapes");

  // 7. Topic and subscriber lifecycle with pagination and isolation.
  const topic = await api(project, key, "POST", "/v1/messaging/topics", {
    json: {
      topicId: "proof-topic",
      name: "Proof topic",
      description: "Initial",
      subscribe: ["users", "user:member-a"],
      qos: 1,
      expiry: 60,
    },
    status: 201,
  });
  assert.equal(topic.$id, "proof-topic");
  assert.equal(topic.qos, 1);
  assert.equal(topic.expiry, 60);
  assert.equal(topic.emailTotal, 0);
  const listedTopics = await api(project, key, "GET", "/v1/messaging/topics?search=Proof&total=false");
  assert.equal(listedTopics.total, 0);
  assert.equal(listedTopics.topics.length, 1);
  assert.equal(listedTopics.topics[0].$id, "proof-topic");
  await api(other, otherKey, "POST", "/v1/messaging/topics", {
    json: { topicId: "proof-topic", name: "Other proof topic" },
    status: 201,
  });
  const otherTopic = await api(other, otherKey, "GET", "/v1/messaging/topics/proof-topic");
  assert.equal(otherTopic.name, "Other proof topic");
  const updatedTopic = await api(project, key, "PATCH", "/v1/messaging/topics/proof-topic", {
    json: { name: "Proof topic updated", description: "Updated", qos: null, expiry: null, subscribe: ["users"] },
  });
  assert.equal(updatedTopic.name, "Proof topic updated");
  assert.equal(updatedTopic.qos, null);
  assert.equal(updatedTopic.expiry, null);
  assert.deepEqual(updatedTopic.subscribe, ["users"]);
  const originalSequence = (
    await db
      .prepare("SELECT sequence FROM platform_messaging_topics WHERE project_id=? AND id=?")
      .bind(project, "proof-topic")
      .first()
  ).sequence;
  pass("topic create, read and update");

  for (const [topicId, targetId, status] of [
    ["proof-topic", "member-a-email", 201],
    ["proof-topic", "member-a-sms", 201],
    ["proof-topic", "member-a-push", 201],
    ["proof-topic", "member-b-email", 404],
  ]) {
    await api(project, key, "POST", `/v1/messaging/topics/${topicId}/subscribers`, {
      json: { subscriberId: `subscriber-${targetId}`, targetId },
      status,
    });
  }
  const counts = await api(project, key, "GET", "/v1/messaging/topics/proof-topic");
  assert.equal(counts.emailTotal, 1);
  assert.equal(counts.smsTotal, 1);
  assert.equal(counts.pushTotal, 1);
  const subscriberPage = await api(
    project,
    key,
    "GET",
    `/v1/messaging/topics/proof-topic/subscribers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "limit", values: [2] }),
    )}`,
  );
  assert.equal(subscriberPage.total, 3);
  assert.equal(subscriberPage.subscribers.length, 2);
  const nextSubscriber = await api(
    project,
    key,
    "GET",
    `/v1/messaging/topics/proof-topic/subscribers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "limit", values: [2] }),
    )}&queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "cursorAfter", values: [subscriberPage.subscribers.at(-1).$id] }),
    )}`,
  );
  assert.equal(nextSubscriber.subscribers.length, 1);
  const smsOnly = await api(
    project,
    key,
    "GET",
    `/v1/messaging/topics/proof-topic/subscribers?queries%5B%5D=${encodeURIComponent(
      JSON.stringify({ method: "equal", attribute: "providerType", values: ["sms"] }),
    )}`,
  );
  assert.equal(smsOnly.total, 1);
  assert.equal(smsOnly.subscribers[0].providerType, "sms");
  const oneSubscriber = await api(
    project,
    key,
    "GET",
    "/v1/messaging/topics/proof-topic/subscribers/subscriber-member-a-email",
  );
  assert.equal(oneSubscriber.userId, userA);
  assert.equal(oneSubscriber.userName, userA);
  await api(project, key, "DELETE", "/v1/messaging/topics/proof-topic/subscribers/subscriber-member-a-sms", {
    status: 204,
  });
  const afterDelete = await api(project, key, "GET", "/v1/messaging/topics/proof-topic");
  assert.equal(afterDelete.smsTotal, 0);
  assert.equal(afterDelete.emailTotal, 1);
  pass("subscriber lifecycle, counts and pagination");

  await api(project, key, "DELETE", "/v1/messaging/topics/proof-topic", { status: 204 });
  await api(project, key, "GET", "/v1/messaging/topics/proof-topic", { status: 404 });
  await api(project, key, "GET", "/v1/messaging/topics/proof-topic/subscribers", { status: 404 });
  assert.equal((await api(other, otherKey, "GET", "/v1/messaging/topics/proof-topic")).name, "Other proof topic");
  const recreated = await api(project, key, "POST", "/v1/messaging/topics", {
    json: { topicId: "proof-topic", name: "Proof topic recreated" },
    status: 201,
  });
  assert.equal(recreated.emailTotal, 0);
  const sequence = await db
    .prepare("SELECT sequence FROM platform_messaging_topics WHERE project_id=? AND id=?")
    .bind(project, "proof-topic")
    .first();
  assert.ok(sequence.sequence > originalSequence, "recreation allocates a later topic sequence");
  pass("topic isolation, cascade and recreation");

  // 8. Storage and audit never hold plaintext provider secrets.
  const sealed = await db
    .prepare(
      `SELECT id,sealed_credentials,options,apns_bundle FROM platform_messaging_provider_catalog
       WHERE project_id=? AND provider<>'mock'`,
    )
    .bind(project)
    .all();
  for (const row of sealed.results) {
    const serialized = JSON.stringify(row);
    for (const secret of knownSecrets) {
      assert.ok(!serialized.includes(secret), `sealed provider ${row.id} contains ${secret}`);
    }
  }
  const audits = await db
    .prepare(
      `SELECT audit_event,payload FROM platform_outbox
       WHERE project_id=? AND audit_event IN ('provider.create','provider.update','provider.delete')`,
    )
    .bind(project)
    .all();
  assert.ok(audits.results.length > 0, "provider mutations wrote audits");
  for (const row of audits.results) {
    for (const secret of knownSecrets) {
      assert.ok(!row.payload.includes(secret), `${row.audit_event} audit contains ${secret}`);
    }
    assert.ok(!row.payload.includes('"serviceAccountJSON"'), "audit omits serviceAccountJSON");
  }
  const providerSequence = await db
    .prepare("SELECT high_water FROM platform_messaging_provider_sequences WHERE project_id=?")
    .bind(project)
    .first();
  assert.ok(providerSequence.high_water >= 100, "provider sequence includes the seeded mocks");
  const isolated = await db
    .prepare("SELECT count(*) AS rows FROM platform_messaging_provider_catalog WHERE project_id=? AND id='shared-id'")
    .bind(other)
    .first();
  assert.equal(isolated.rows, 1);
  pass("sealed credentials and audit payloads stay free of secrets");

  await runtime.dispose();
  console.log(`\n${passed.length} scenarios passed`);
} catch (error) {
  await runtime.dispose().catch(() => {});
  throw error;
}