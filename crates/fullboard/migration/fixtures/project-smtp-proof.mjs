import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node project-smtp-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const migrations = resolve(fixtures, "../../worker/migrations");
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "project-smtp-proof:" + scenario, status: "passed" });

const projectId = "smtp-project";
const projectKey = "standard_synthetic_project_smtp_key";
const keyScopes = ["project.read", "project.write"];
const plaintextPassword = "smtp-plaintext-secret";
const digest = (secret) => createHash("sha256").update(secret).digest("hex");

async function migrate(db) {
  for (const file of readdirSync(migrations).filter((file) => file.endsWith(".sql")).sort()) {
    await db.exec(readFileSync(resolve(migrations, file), "utf8"));
  }
}

function metadata(overrides = {}) {
  return {
    teamId: "smtp-team",
    $createdAt: "2026-01-01T00:00:00.000+00:00",
    $updatedAt: "2026-01-01T00:00:00.000+00:00",
    $permissions: [],
    ...overrides,
  };
}

async function seed(db, projectMetadata) {
  await db.batch([
    db
      .prepare("INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata) VALUES(?1,?2,'{}',?3)")
      .bind(projectId, "SMTP Project", JSON.stringify(projectMetadata)),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?1,?2,?3,?4,?5)",
      )
      .bind(
        projectId,
        "smtp-key",
        digest(projectKey),
        JSON.stringify(keyScopes),
        JSON.stringify({ $id: "smtp-key", name: "SMTP proof" }),
      ),
  ]);
}

function runtimeFor(state, { email = true } = {}) {
  return new Miniflare(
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
      resourcePersistencePath: resolve(state),
      resourceTmpPath: resolve(state),
      queueProducers: { EVENTS: "project-smtp-events" },
      queueConsumers: { "project-smtp-events": { maxBatchSize: 50, maxBatchTimeout: 1 } },
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      email: email
        ? {
            send_email: [
              {
                name: "AUTH_EMAIL",
                allowed_sender_addresses: ["noreply@example.test"],
                allowed_destination_addresses: ["allowed@example.test"],
              },
            ],
          }
        : undefined,
      bindings: {
        APP_LOCALE: "en",
        _APP_OPENSSL_KEY_V1: "synthetic-project-smtp-key",
        AUTH_EMAIL_FROM: "platform@example.test",
      },
    }),
  );
}

async function request(runtime, method, path, { json, key = projectKey, project = projectId, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project };
  if (key) headers["x-appwrite-key"] = key;
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

function emailTexts(state) {
  const found = [];
  const walk = (directory) => {
    let entries;
    try {
      entries = readdirSync(directory, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const path = resolve(directory, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (entry.name.endsWith(".txt") && path.includes("/email-text/")) {
        found.push(readFileSync(path, "utf8"));
      }
    }
  };
  walk(resolve(state, "email"));
  return found;
}

async function waitForEmailTexts(state, count) {
  const deadline = Date.now() + 5_000;
  while (Date.now() < deadline) {
    const texts = emailTexts(state);
    if (texts.length >= count) return texts;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return emailTexts(state);
}

const projectMetadata = async (db) => {
  const row = await db.prepare("SELECT project_metadata FROM platform_projects WHERE id=?1").bind(projectId).first();
  assert.ok(row, "the project row exists");
  return JSON.parse(row.project_metadata);
};

const smtpRow = async (db) => (await projectMetadata(db)).smtp ?? {};

const sealed = (value) => {
  assert.equal(typeof value, "string", "the stored password is a string");
  const envelope = JSON.parse(value);
  assert.equal(envelope.version, 1, "the stored password records the key version");
  assert.equal(typeof envelope.nonce, "string");
  assert.equal(typeof envelope.data, "string");
  assert.notEqual(envelope.nonce, "");
  assert.notEqual(envelope.data, "");
  return envelope;
};

// 1. Configuration validation. Every refusal is a 400 argument error raised
// before the project row is touched.
const invalidUpdates = [
  [{ host: "https://smtp.example.test" }, /host/],
  [{ host: "smtp.example.test/path" }, /host/],
  [{ host: "127.0.0.1" }, /host/],
  [{ host: "[::1]" }, /host/],
  [{ host: "localhost" }, /host/],
  [{ host: "smtp..example.test" }, /host/],
  [{ port: 70_000 }, /port/],
  [{ port: -1 }, /port/],
  [{ port: "not-a-port" }, /port/],
  [{ senderEmail: "not-an-email" }, /senderEmail/],
  [{ replyToEmail: "missing-at.example.test" }, /replyToEmail/],
  [{ secure: "starttls" }, /secure/],
  [{ senderName: "Line\nInjected" }, /control/],
  [{ replyToName: "Line\rInjected" }, /control/],
  [{ enabled: "yes" }, /enabled/],
];

async function run() {
  const runtime = runtimeFor(dataDirectory);
  const db = await runtime.getD1Database("PLATFORM");
  try {
    await migrate(db);
    await seed(db, metadata());

    await request(runtime, "PATCH", "/project/smtp", { json: { senderName: "No key" }, key: null, status: 401 }).then(
      (body) => assert.equal(body.type, "general_unauthorized_scope"),
    );

    for (const [json, message] of invalidUpdates) {
      const failure = await request(runtime, "PATCH", "/project/smtp", { json, status: 400 });
      assert.equal(failure.type, "general_argument_invalid", JSON.stringify(json));
      assert.match(failure.message, message, JSON.stringify(json));
    }
    // Enabling without a sender is refused.
    const missingSender = await request(runtime, "PATCH", "/project/smtp", {
      json: { enabled: true },
      status: 400,
    });
    assert.match(missingSender.message, /senderEmail/);
    // A port without a host is refused while enabled.
    const portWithoutHost = await request(runtime, "PATCH", "/project/smtp", {
      json: { enabled: true, port: 587, senderEmail: "noreply@example.test" },
      status: 400,
    });
    assert.match(portWithoutHost.message, /host/);
    passed("configuration_validation");

    // 2. Sealed password: write-only, bound to the server it was set for.
    const created = await request(runtime, "PATCH", "/project/smtp", {
      json: {
        host: "smtp.example.test",
        port: 587,
        secure: "tls",
        username: "relay-user",
        password: plaintextPassword,
        senderEmail: "noreply@example.test",
        senderName: "Sender Name",
        replyToEmail: "reply@example.test",
        replyToName: "Reply Name",
        enabled: true,
      },
    });
    assert.equal(created.smtpEnabled, true);
    assert.equal(created.smtpHost, "smtp.example.test");
    assert.equal(created.smtpPort, 587);
    assert.equal(created.smtpPassword, "", "the write-only password is never returned");
    let stored = await smtpRow(db);
    assert.equal(stored.password.includes(plaintextPassword), false, "the plaintext password is not stored");
    const firstEnvelope = sealed(stored.password);
    const project = await request(runtime, "GET", "/project");
    assert.equal(project.smtpPassword, "", "the project model keeps the password write-only");
    passed("sealed_password_storage");

    // 3. A server change cannot reuse the stored password.
    const passwordRequired = await request(runtime, "PATCH", "/project/smtp", {
      json: { host: "smtp2.example.test" },
      status: 400,
    });
    assert.match(passwordRequired.message, /password/);
    await request(runtime, "PATCH", "/project/smtp", {
      json: { host: "smtp2.example.test", password: "second-secret" },
    });
    const second = await smtpRow(db);
    assert.equal(second.password.includes("second-secret"), false);
    assert.notEqual(second.password, stored.password, "a new password is sealed again");
    sealed(second.password);
    passed("server_bound_sealed_password");

    // 4. A custom SMTP server cannot be dialled, and the test route must say
    // so instead of reporting a send through the platform binding.
    const custom = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 501,
    });
    assert.equal(custom.type, "general_service_unsupported");
    assert.match(custom.message, /SMTP transport/);
    const inline = await request(runtime, "POST", "/project/smtp/tests", {
      json: {
        emails: ["allowed@example.test"],
        host: "smtp.example.test",
        port: 587,
        senderEmail: "noreply@example.test",
        senderName: "Sender Name",
      },
      status: 501,
    });
    assert.equal(inline.type, "general_service_unsupported");
    assert.match(inline.message, /SMTP transport/);
    passed("custom_server_is_refused");

    // 5. Test-route input validation.
    for (const json of [
      { emails: [] },
      { emails: Array.from({ length: 11 }, (_, index) => `user${index}@example.test`) },
      { emails: ["not-an-email"] },
      {
        emails: ["allowed@example.test"],
        host: "smtp.example.test",
        port: 0,
        senderEmail: "noreply@example.test",
      },
      {
        emails: ["allowed@example.test"],
        host: "smtp.example.test",
        port: 587,
        senderEmail: "not-an-email",
      },
      {
        emails: ["allowed@example.test"],
        host: "localhost",
        port: 587,
        senderEmail: "noreply@example.test",
      },
    ]) {
      const failure = await request(runtime, "POST", "/project/smtp/tests", { json, status: 400 });
      assert.equal(failure.type, "general_argument_invalid");
    }
    passed("test_input_validation");

    // 6. A corrupt sealed password is a configuration read error, never a
    // false 501 or a fake success.
    const corrupt = await projectMetadata(db);
    corrupt.smtp.password = JSON.stringify({ version: 1, nonce: "broken", data: "broken" });
    await db
      .prepare("UPDATE platform_projects SET project_metadata=?1 WHERE id=?2")
      .bind(JSON.stringify(corrupt), projectId)
      .run();
    const corruptTest = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 500,
    });
    assert.equal(corruptTest.type, "general_server_error");
    assert.match(corruptTest.message, /password could not be read/);
    passed("corrupt_sealed_password");

    // 7. Identity-only configuration uses the platform binding with the
    // project's sender and reply-to instead of the platform sender.
    await request(runtime, "PATCH", "/project/smtp", {
      json: {
        host: "",
        port: 0,
        password: "",
        senderEmail: "noreply@example.test",
        senderName: "Sender Name",
        replyToEmail: "reply@example.test",
        replyToName: "Reply Name",
        enabled: true,
      },
    });
    assert.equal((await smtpRow(db)).host, "");
    assert.equal((await smtpRow(db)).port, 0);
    const before = emailTexts(dataDirectory).length;
    const sent = await runtime.dispatchFetch("http://127.0.0.1/v1/project/smtp/tests", {
      method: "POST",
      headers: { "x-appwrite-project": projectId, "x-appwrite-key": projectKey, "content-type": "application/json" },
      body: JSON.stringify({ emails: ["allowed@example.test"] }),
    });
    const body = await sent.text();
    assert.equal(sent.status, 204, body);
    const texts = await waitForEmailTexts(dataDirectory, before + 1);
    assert.equal(texts.length, before + 1, "the binding sent exactly one additional message");
    const message = texts[texts.length - 1];
    assert.match(message, /From: Sender Name \(noreply@example\.test\)/);
    assert.match(message, /Reply-To: Reply Name \(reply@example\.test\)/);
    passed("platform_transport_identity");

    // 8. A sender the binding refuses is a deterministic refusal, not a send.
    await request(runtime, "PATCH", "/project/smtp", { json: { senderEmail: "unverified@example.test" } });
    const beforeRefusal = emailTexts(dataDirectory).length;
    const refused = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 503,
    });
    assert.equal(refused.type, "general_smtp_disabled");
    assert.match(refused.message, /platform email transport/);
    assert.equal(emailTexts(dataDirectory).length, beforeRefusal, "a refused sender sent nothing");
    await request(runtime, "PATCH", "/project/smtp", { json: { senderEmail: "noreply@example.test" } });
    passed("binding_refusal_is_not_success");

    // 9. A recipient the binding refuses is reported, not queued.
    const beforeRecipient = emailTexts(dataDirectory).length;
    const blocked = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["blocked@example.test"] },
      status: 503,
    });
    assert.equal(blocked.type, "general_smtp_disabled");
    assert.equal(emailTexts(dataDirectory).length, beforeRecipient);
    passed("binding_recipient_refusal");

    // 10. Disabled SMTP is refused before any send.
    await request(runtime, "PATCH", "/project/smtp", { json: { enabled: false } });
    const disabled = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 400,
    });
    assert.match(disabled.message, /must be enabled/);
    await request(runtime, "PATCH", "/project/smtp", { json: { enabled: true } });
    passed("disabled_configuration");

    // 11. Legacy plaintext passwords are upgraded on the next write and stay
    // readable while a server is configured.
    const legacy = await projectMetadata(db);
    legacy.smtp = {
      enabled: true,
      host: "smtp.example.test",
      port: 587,
      secure: "tls",
      password: "legacy-plaintext",
      senderEmail: "noreply@example.test",
      senderName: "Legacy Sender",
      replyToEmail: "",
      replyToName: "",
    };
    await db
      .prepare("UPDATE platform_projects SET project_metadata=?1 WHERE id=?2")
      .bind(JSON.stringify(legacy), projectId)
      .run();
    await request(runtime, "PATCH", "/project/smtp", { json: { senderName: "Upgraded Sender" } });
    const upgraded = await smtpRow(db);
    assert.equal(upgraded.password.includes("legacy-plaintext"), false);
    sealed(upgraded.password);
    const legacyTest = await request(runtime, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 501,
    });
    assert.equal(legacyTest.type, "general_service_unsupported");
    passed("legacy_password_upgrade");

    // 12. Clearing the password leaves an empty value, not a seal of nothing.
    await request(runtime, "PATCH", "/project/smtp", { json: { password: "" } });
    assert.equal((await smtpRow(db)).password, "");
    passed("password_clear");

    // 13. The audit trail records every successful update.
    const audit = await db
      .prepare("SELECT count(*) AS total FROM platform_outbox WHERE audit_event='project.smtp.update'")
      .first();
    assert.equal(audit.total >= 10, true);
    passed("smtp_audit");
  } finally {
    await runtime.dispose();
  }

  // 14. Without the binding, the test route says so deterministically instead
  // of reporting a send.
  const bareState = resolve(dataDirectory, "no-email");
  const bare = runtimeFor(bareState, { email: false });
  const bareDb = await bare.getD1Database("PLATFORM");
  try {
    await migrate(bareDb);
    await seed(
      bareDb,
      metadata({
        smtp: {
          enabled: true,
          host: "",
          port: 0,
          senderEmail: "noreply@example.test",
          senderName: "Sender Name",
          replyToEmail: "reply@example.test",
          replyToName: "Reply Name",
        },
      }),
    );
    const missing = await request(bare, "POST", "/project/smtp/tests", {
      json: { emails: ["allowed@example.test"] },
      status: 503,
    });
    assert.equal(missing.type, "general_smtp_disabled");
    assert.match(missing.message, /not configured/);
    passed("missing_binding");
  } finally {
    await bare.dispose();
  }

  process.stdout.write(
    JSON.stringify({ suite: "project-smtp-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
}

await run();