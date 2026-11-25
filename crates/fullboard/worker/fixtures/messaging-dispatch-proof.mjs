// Network messaging dispatch proof.
//
// Run from the repository root after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   node crates/fullboard/worker/fixtures/messaging-dispatch-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-messaging-network-state
//
// The proof applies every D1 migration to a fresh persistence directory, seeds
// projects, providers, users, targets and queue keys, then drives the real
// Worker bundle with Miniflare. Provider traffic goes through a local mock HTTP
// endpoint; nothing reaches the network.
//
// It covers the reference dispatch contract for queued messages:
//   - Resend email, Twilio SMS and mock push deliver, store a provider receipt
//     and mark the recipient `recorded`;
//   - a transient provider answer is retried with backoff and then delivers;
//   - a permanent provider refusal fails only its recipient with the provider error;
//   - a project without an enabled provider for the channel fails with the
//     documented `No enabled provider found.` error and sends nothing;
//   - a disabled provider (and a provider for another channel) is never used;
//   - an unsupported push adapter fails explicitly instead of fabricating success;
//   - the native Appwrite push path still delivers over MQTT without an HTTP send.
// The existing MQTT-only proof lives in
// `crates/fullboard/migration/fixtures/messaging-dispatch-proof.mjs`; this file
// proves the network half of the same pipeline.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node messaging-dispatch-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const migrations = new URL("../migrations/", import.meta.url);
const bundleDirectory = resolve(bundle);
const fixtureOrigin = "http://127.0.0.1:18099";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "messaging-dispatch-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};
const requests = [];
const transientAttempts = new Map();

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(bundleDirectory, "index.js") },
      { type: "CompiledWasm", path: resolve(bundleDirectory, "index_bg.wasm") },
    ],
    modulesRoot: bundleDirectory,
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "messaging-network-events" },
    queueConsumers: { "messaging-network-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      _APP_ENV: "development",
      _APP_OPENSSL_KEY_V1: "synthetic-messaging-network-proof-key",
      APP_MESSAGING_DELIVERY_FIXTURE_ORIGIN: fixtureOrigin,
      _APP_MESSAGING_DELIVERY_RETRY_MS: "0",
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
      if (path === "/api.resend.com/emails") {
        const payload = JSON.parse(body);
        const to = payload.to?.[0] ?? "";
        if (to === "transient@example.test") {
          const attempt = (transientAttempts.get(to) ?? 0) + 1;
          transientAttempts.set(to, attempt);
          if (attempt === 1) {
            return Response.json({ message: "temporarily unavailable" }, { status: 503 });
          }
        }
        if (to === "permanent@example.test") {
          return Response.json({ message: "The recipient address is invalid." }, { status: 422 });
        }
        return Response.json({ id: "re_" + to.replace(/[^a-z0-9]/gi, "_") });
      }
      if (path === "/api.twilio.com/2010-04-01/Accounts/ACsynthetic/Messages.json") {
        return Response.json({ sid: "SM_synthetic_receipt", status: "queued" }, { status: 201 });
      }
      if (path === "/mock-push") {
        return Response.json({ id: "mock_push_receipt" });
      }
      return Response.json({ message: "unexpected outbound request" }, { status: 404 });
    },
  }),
);

// D1 `exec` does not carry a multi-line statement and migrations contain triggers whose
// BEGIN ... END; body must stay whole, so split on line-ending semicolons only outside a trigger.
function split(sql) {
  const statements = [];
  let current = [];
  let trigger = false;
  for (const line of sql.split(/\r?\n/)) {
    const trimmed = line.trim();
    current.push(line);
    if (!trigger) {
      if (trimmed.endsWith("BEGIN")) {
        trigger = true;
      } else if (trimmed.endsWith(";") && !trimmed.startsWith("--")) {
        statements.push(current.join("\n"));
        current = [];
      }
    } else if (line === "END;") {
      trigger = false;
      statements.push(current.join("\n"));
      current = [];
    }
  }
  const rest = current.join("\n").trim();
  if (rest) statements.push(rest);
  return statements.filter((statement) => statement.split("\n").some((line) => !line.trim().startsWith("--")));
}

const projects = {
  email: "proof-network-email",
  sms: "proof-network-sms",
  pushMock: "proof-network-push-mock",
  pushNative: "proof-network-push-native",
  pushUnsupported: "proof-network-push-unsupported",
  emailNone: "proof-network-email-none",
  emailDisabled: "proof-network-email-disabled",
};
const secret = (name) => "synthetic_network_" + name;
const digest = (value) => createHash("sha256").update(value).digest("hex");
const scopes = JSON.stringify([
  "messages.read",
  "messages.write",
  "providers.read",
  "providers.write",
  "targets.write",
]);

try {
  const db = await runtime.getD1Database("PLATFORM");
  const queue = await runtime.getQueueProducer("EVENTS");
  const migrated = await db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_messaging_messages'")
    .first();
  if (!migrated) {
    for (const name of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
      for (const migration of split(readFileSync(new URL(name, migrations), "utf8"))) {
        await db.prepare(migration).run();
      }
    }
  }

  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => statement(sql, ...values).first();

  const profile = (id, targets) => JSON.stringify({ name: id, targets });
  const target = (id, providerType, providerId, identifier) => ({
    $id: id,
    providerType,
    providerId,
    identifier,
    expired: false,
  });
  const user = (project, id, targets) =>
    statement(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
      project,
      id,
      profile(id, targets),
    );
  const providerRow = (project, id, sequence, provider, channel, enabled, options = {}) =>
    statement(
      "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
      project,
      id,
      sequence,
      provider,
      id,
      channel,
      enabled,
      JSON.stringify(options),
      stamp,
      stamp,
    );

  const seeds = [];
  for (const project of Object.values(projects)) {
    seeds.push(statement("INSERT INTO platform_projects(id) VALUES(?)", project));
    seeds.push(statement("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)", project, digest(secret(project)), scopes));
  }
  seeds.push(
    user(projects.sms, "sms-user", [target("sms-target", "sms", "twilio", "+16175550123")]),
    user(projects.pushMock, "mock-user", [target("mock-target", "push", "mock-push", "mock-push-token")]),
    user(projects.pushNative, "native-user", [target("native-target", "push", "native", "native-token")]),
    user(projects.pushUnsupported, "apns-user", [target("apns-target", "push", "apns", "apns-token")]),
    providerRow(projects.pushMock, "mock-push", 1, "mock", "push", 1, { endpoint: fixtureOrigin + "/mock-push" }),
  );
  await db.batch(seeds);

  async function api(project, method, path, { json, status = 200 } = {}) {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": secret(project) };
    if (json !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: json === undefined ? undefined : JSON.stringify(json),
    });
    const text = await response.text();
    const body = text === "" ? null : JSON.parse(text);
    assert.equal(response.status, status, `${method} ${path}: ${text}`);
    return body;
  }

  async function createProvider(project, kind, body) {
    return api(project, "POST", `/v1/messaging/providers/${kind}`, {
      json: { name: `Proof ${kind}`, enabled: true, ...body },
      status: 201,
    });
  }

  const wake = (project, id, sequence) => ({
    id: "",
    message_plan: { project_id: project, message_id: id, message_sequence: String(sequence) },
  });

  async function createMessage(project, channel, body) {
    const created = await api(project, "POST", `/v1/messaging/messages/${channel}`, { json: body, status: 201 });
    const row = await get(
      "SELECT CAST(sequence AS TEXT) AS sequence FROM platform_messaging_messages WHERE (project_id,id)=(?,?)",
      project,
      body.messageId,
    );
    assert.ok(row, "the message was stored before its dispatch wake");
    // The API announce races the explicit wake; both are safe and one of them wins.
    await queue.send(wake(project, body.messageId, row.sequence));
    return created;
  }

  async function message(project, id, timeout = 30_000) {
    const deadline = Date.now() + timeout;
    do {
      const value = await api(project, "GET", `/v1/messaging/messages/${id}`);
      if (["sent", "failed"].includes(value.status)) return value;
      await wait(100);
    } while (Date.now() < deadline);
    throw new Error("Message did not reach a terminal status: " + id);
  }

  const recipients = (project, id) =>
    statement(
      "SELECT destination,kind,mode,mqtt_state,mqtt_error FROM platform_messaging_delivery_recipients WHERE (project_id,message_id)=(?,?) ORDER BY destination",
      project,
      id,
    ).all();

  const outbound = (path) => requests.filter((entry) => new URL(entry.url).pathname === path);

  // ---------------------------------------------------------------------------
  // Provider setup. Resend and Twilio go through the real adapter shapes; APNS
  // is configured so the unsupported path can be proven below.
  // ---------------------------------------------------------------------------
  await createProvider(projects.email, "resend", {
    providerId: "email-provider",
    apiKey: "re_synthetic_key",
    fromEmail: "proof@example.test",
    fromName: "Proof",
  });
  await createProvider(projects.sms, "twilio", {
    providerId: "sms-provider",
    accountSid: "ACsynthetic",
    authToken: "synthetic_token",
    from: "+16175550999",
  });
  await createProvider(projects.pushNative, "appwrite", { providerId: "native", qos: 1 });
  await createProvider(projects.pushUnsupported, "apns", {
    providerId: "apns",
    authKey: "synthetic_apns_key",
    authKeyId: "KEY01",
    teamId: "TEAM01",
    bundleId: "com.example.proof",
  });
  await createProvider(projects.emailDisabled, "resend", {
    providerId: "disabled-email",
    apiKey: "re_disabled_key",
    fromEmail: "disabled@example.test",
    enabled: false,
  });
  await createProvider(projects.emailDisabled, "twilio", {
    providerId: "other-channel",
    accountSid: "ACsynthetic",
    authToken: "synthetic_token",
    from: "+16175550999",
  });

  // ---------------------------------------------------------------------------
  // Email through Resend: the provider answer is a delivery, the receipt is
  // stored, and the message moves processing -> sent.
  // ---------------------------------------------------------------------------
  await createMessage(projects.email, "email", {
    messageId: "email-ok",
    subject: "Network proof",
    content: "Delivered by the network adapter.",
    emails: ["ok@example.test"],
  });
  const email = await message(projects.email, "email-ok");
  assert.equal(email.status, "sent");
  assert.equal(email.deliveredTotal, 1);
  assert.deepEqual(email.deliveryErrors, []);
  const emailRecipient = (await recipients(projects.email, "email-ok")).results[0];
  assert.equal(emailRecipient.kind, "email");
  assert.equal(emailRecipient.mqtt_state, "recorded");
  assert.equal(JSON.parse(emailRecipient.mqtt_error).provider, "resend");
  assert.equal(JSON.parse(emailRecipient.mqtt_error).id, "re_ok_example_test");
  const emailRequest = outbound("/api.resend.com/emails").find((entry) => JSON.parse(entry.body).to.includes("ok@example.test"));
  assert.ok(emailRequest, "Resend received the queued email");
  assert.equal(emailRequest.headers.authorization, "Bearer re_synthetic_key");
  assert.deepEqual(JSON.parse(emailRequest.body), {
    from: "Proof <proof@example.test>",
    to: ["ok@example.test"],
    subject: "Network proof",
    text: "Delivered by the network adapter.",
  });
  assert.match(emailRequest.headers["idempotency-key"] ?? "", /^[0-9a-f]{64}$/);
  passed("email_provider_success");

  // ---------------------------------------------------------------------------
  // SMS through Twilio: the form matches the reference and the SID is stored.
  // ---------------------------------------------------------------------------
  await createMessage(projects.sms, "sms", {
    messageId: "sms-ok",
    content: "Network SMS proof",
    users: ["sms-user"],
  });
  const sms = await message(projects.sms, "sms-ok");
  assert.equal(sms.status, "sent");
  assert.equal(sms.deliveredTotal, 1);
  assert.deepEqual(sms.deliveryErrors, []);
  const smsRecipient = (await recipients(projects.sms, "sms-ok")).results[0];
  assert.equal(smsRecipient.kind, "target");
  assert.equal(smsRecipient.mqtt_state, "recorded");
  assert.deepEqual(JSON.parse(smsRecipient.mqtt_error), { provider: "twilio", id: "SM_synthetic_receipt" });
  const smsRequest = outbound("/api.twilio.com/2010-04-01/Accounts/ACsynthetic/Messages.json");
  assert.equal(smsRequest.length, 1, "Twilio received exactly one SMS request");
  assert.equal(
    smsRequest[0].headers.authorization,
    "Basic " + Buffer.from("ACsynthetic:synthetic_token").toString("base64"),
  );
  const form = new URLSearchParams(smsRequest[0].body);
  assert.equal(form.get("To"), "+16175550123");
  assert.equal(form.get("From"), "+16175550999");
  assert.equal(form.get("Body"), "Network SMS proof");
  passed("sms_provider_success");

  // ---------------------------------------------------------------------------
  // Push through the mock adapter: the adapter body is the reference push shape.
  // ---------------------------------------------------------------------------
  await createMessage(projects.pushMock, "push", {
    messageId: "push-ok",
    title: "Push proof",
    body: "Delivered by the mock push adapter.",
    data: { kind: "proof" },
    users: ["mock-user"],
  });
  const push = await message(projects.pushMock, "push-ok");
  assert.equal(push.status, "sent");
  assert.equal(push.deliveredTotal, 1);
  assert.deepEqual(push.deliveryErrors, []);
  const pushRecipient = (await recipients(projects.pushMock, "push-ok")).results[0];
  assert.equal(pushRecipient.kind, "target");
  assert.equal(pushRecipient.mqtt_state, "recorded");
  assert.deepEqual(JSON.parse(pushRecipient.mqtt_error), { provider: "mock", id: "mock_push_receipt" });
  const pushRequest = outbound("/mock-push");
  assert.equal(pushRequest.length, 1);
  assert.deepEqual(JSON.parse(pushRequest[0].body), {
    to: ["mock-push-token"],
    title: "Push proof",
    body: "Delivered by the mock push adapter.",
    data: { kind: "proof" },
    priority: "high",
  });
  passed("push_provider_success");

  // ---------------------------------------------------------------------------
  // Transient failure: the first 503 is retried, the second answer delivers.
  // ---------------------------------------------------------------------------
  await createMessage(projects.email, "email", {
    messageId: "email-transient",
    subject: "Transient proof",
    content: "Retried once.",
    emails: ["transient@example.test"],
  });
  const transient = await message(projects.email, "email-transient");
  assert.equal(transient.status, "sent");
  assert.equal(transient.deliveredTotal, 1);
  assert.equal(transientAttempts.get("transient@example.test"), 2, "the transient answer was retried exactly once");
  assert.equal(
    outbound("/api.resend.com/emails").filter((entry) => JSON.parse(entry.body).to.includes("transient@example.test")).length,
    2,
  );
  passed("transient_retry");

  // ---------------------------------------------------------------------------
  // Permanent refusal: one request, terminal failure, provider error retained.
  // ---------------------------------------------------------------------------
  await createMessage(projects.email, "email", {
    messageId: "email-permanent",
    subject: "Permanent proof",
    content: "Refused.",
    emails: ["permanent@example.test"],
  });
  const permanent = await message(projects.email, "email-permanent");
  assert.equal(permanent.status, "failed");
  assert.equal(permanent.deliveredTotal, 0);
  assert.match(permanent.deliveryErrors.join(" "), /The recipient address is invalid\./);
  assert.equal(
    outbound("/api.resend.com/emails").filter((entry) => JSON.parse(entry.body).to.includes("permanent@example.test")).length,
    1,
    "a permanent refusal is not retried",
  );
  const permanentRecipient = (await recipients(projects.email, "email-permanent")).results[0];
  assert.equal(permanentRecipient.mqtt_state, "failed");
  assert.match(permanentRecipient.mqtt_error, /The recipient address is invalid\./);
  passed("permanent_failure");

  // ---------------------------------------------------------------------------
  // No provider configured for the channel: the documented failure, no request.
  // ---------------------------------------------------------------------------
  await createMessage(projects.emailNone, "email", {
    messageId: "email-none",
    subject: "No provider",
    content: "Nowhere to send.",
    emails: ["none@example.test"],
  });
  const none = await message(projects.emailNone, "email-none");
  assert.equal(none.status, "failed");
  assert.deepEqual(none.deliveryErrors, ["No enabled provider found."]);
  assert.equal(
    outbound("/api.resend.com/emails").filter((entry) => JSON.parse(entry.body).to.includes("none@example.test")).length,
    0,
  );
  passed("provider_not_configured");

  // ---------------------------------------------------------------------------
  // A disabled provider and a provider for another channel are both ignored.
  // ---------------------------------------------------------------------------
  await createMessage(projects.emailDisabled, "email", {
    messageId: "email-disabled",
    subject: "Disabled provider",
    content: "Must not send.",
    emails: ["disabled@example.test"],
  });
  const disabled = await message(projects.emailDisabled, "email-disabled");
  assert.equal(disabled.status, "failed");
  assert.deepEqual(disabled.deliveryErrors, ["No enabled provider found."]);
  assert.equal(
    outbound("/api.resend.com/emails").filter((entry) => JSON.parse(entry.body).to.includes("disabled@example.test")).length,
    0,
  );
  assert.equal(
    outbound("/api.twilio.com/2010-04-01/Accounts/ACsynthetic/Messages.json").filter((entry) => {
      const fields = new URLSearchParams(entry.body);
      return fields.get("To") === "disabled@example.test";
    }).length,
    0,
  );
  passed("disabled_provider_and_wrong_channel");

  // ---------------------------------------------------------------------------
  // Unsupported APNs: terminal, explicit, and never a fabricated success.
  // ---------------------------------------------------------------------------
  await createMessage(projects.pushUnsupported, "push", {
    messageId: "push-unsupported",
    title: "Unsupported",
    body: "APNs is not ported.",
    users: ["apns-user"],
  });
  const unsupported = await message(projects.pushUnsupported, "push-unsupported");
  assert.equal(unsupported.status, "failed");
  assert.equal(unsupported.deliveredTotal, 0);
  assert.match(unsupported.deliveryErrors.join(" "), /apns push provider is not implemented in this worker/);
  const unsupportedRecipient = (await recipients(projects.pushUnsupported, "push-unsupported")).results[0];
  assert.equal(unsupportedRecipient.mqtt_state, "failed");
  assert.match(unsupportedRecipient.mqtt_error, /not implemented in this worker/);
  passed("unsupported_provider_failure");

  // ---------------------------------------------------------------------------
  // Native Appwrite push still uses the MQTT ledger and makes no HTTP request.
  // ---------------------------------------------------------------------------
  await createMessage(projects.pushNative, "push", {
    messageId: "push-native",
    title: "Native",
    body: "MQTT only.",
    users: ["native-user"],
  });
  const native = await message(projects.pushNative, "push-native");
  assert.equal(native.status, "sent");
  assert.equal(native.deliveredTotal, 1);
  assert.deepEqual(native.deliveryErrors, []);
  const nativeRecipient = (await recipients(projects.pushNative, "push-native")).results[0];
  assert.equal(nativeRecipient.kind, "mqtt-user");
  assert.equal(nativeRecipient.mqtt_state, "recorded");
  assert.equal(nativeRecipient.mqtt_error, null);
  const publication = await get(
    "SELECT wire_topic FROM platform_messaging_mqtt_publications WHERE (project_id,message_id)=(?,?)",
    projects.pushNative,
    "push-native",
  );
  assert.equal(publication.wire_topic, "users/native-user");
  assert.equal(outbound("/mock-push").length, 1, "the native push did not use the network push adapter");
  passed("native_mqtt_push");

  process.stdout.write(
    JSON.stringify({
      suite: "messaging-dispatch-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}