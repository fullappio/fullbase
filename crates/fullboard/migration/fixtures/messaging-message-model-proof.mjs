// Message model proof.
//
// Run after building the Worker bundle and the migration binary, with a fresh
// state directory:
//
//   node crates/fullboard/migration/fixtures/messaging-message-model-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-messaging-message-model-state \
//     target/debug/fullboard-migration
//
// The proof applies every D1 migration itself, seeds one project, its key and a
// user with an email and an SMS target, imports historical messages through
// `messaging-sql`, then drives the Worker bundle with Miniflare. It proves the
// reference answers captured from the frozen reference in the A/B run:
//   - `deliveryErrors` is `[]`, never null, on a new draft and on an imported
//     message that has no delivery errors (the reference decodes the unset
//     array attribute to an empty list);
//   - an SMS message naming an email target answers the exact
//     MESSAGE_TARGET_NOT_SMS description of app/config/errors.php;
//   - an imported scheduled message without a `scheduleInternalId` has no
//     schedule document in the export, so it is never armed for dispatch and an
//     overdue one still answers `message_already_scheduled` to an update or a
//     delete (Messages/Sms/Update.php, Messages/Delete.php); one with a
//     schedule is armed at its scheduled time.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node messaging-message-model-proof.mjs <worker bundle directory> <state directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const project = "parity-message-model";
const key = "standard_synthetic_message_model";
const user = "message-model-owner";
const stamp = "2026-01-01T00:00:00.000+00:00";
const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("ok", scenario);
};

rmSync(resolve(dataDirectory), { recursive: true, force: true });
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
    queueProducers: { EVENTS: "messaging-message-model-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      _APP_ENV: "development",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-message-model-proof-key",
    },
    async outboundService() {
      return Response.json({ message: "unexpected outbound request" }, { status: 404 });
    },
  }),
);

// D1's `exec` runs one statement per line: fold multiline statements and drop
// comments outside quoted strings.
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

async function api(method, path, { json, status = 200 } = {}) {
  const init = { method, headers: { "x-appwrite-project": project, "x-appwrite-key": key } };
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

const target = (id, providerType, identifier) => ({
  $id: id,
  $createdAt: stamp,
  $updatedAt: stamp,
  name: "",
  userId: user,
  providerId: "",
  providerType,
  identifier,
  expired: false,
});

const profile = {
  $id: user,
  $createdAt: stamp,
  $updatedAt: stamp,
  name: user,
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
  targets: [target("model-email", "email", "owner@model.example.test"), target("model-sms", "sms", "+15550100")],
  accessedAt: stamp,
  impersonator: false,
};

const historical = [
  {
    $id: "model-overdue",
    $sequence: "50",
    $createdAt: stamp,
    $updatedAt: stamp,
    providerType: "sms",
    status: "scheduled",
    data: { content: "Historical SMS" },
    targets: ["model-sms"],
    scheduledAt: "2026-01-02T00:00:00.000+00:00",
    scheduleId: "overdue-schedule",
  },
  {
    $id: "model-armed",
    $sequence: "51",
    $createdAt: stamp,
    $updatedAt: stamp,
    providerType: "sms",
    status: "scheduled",
    data: { content: "Future SMS" },
    targets: ["model-sms"],
    scheduledAt: "2099-01-02T12:00:00.000+00:00",
    scheduleId: "armed-schedule",
    scheduleInternalId: "810",
  },
];

try {
  const db = await runtime.getD1Database("PLATFORM");
  const migrations = resolve(here, "../../worker/migrations");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    await db.exec(foldSql(readFileSync(resolve(migrations, file), "utf8")));
  }
  await db.batch([
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, createHash("sha256").update(key).digest("hex"), JSON.stringify(["messages.read", "messages.write"])),
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(project, user, JSON.stringify(profile)),
  ]);
  const imported = execFileSync(importer, ["messaging-sql"], {
    input: historical.map((message) => JSON.stringify({ projectId: project, message })).join("\n") + "\n",
    env: { ...process.env, _APP_OPENSSL_KEY_V1: "synthetic-message-model-proof-key", _APP_OPENSSL_KEY_CURRENT: "1" },
  }).toString();
  await db.exec(foldSql(imported));

  // 1. A new draft and an imported message answer an empty delivery error list.
  const draft = await api("POST", "/v1/messaging/messages/sms", {
    json: { messageId: "model-draft", content: "First draft", draft: true },
    status: 201,
  });
  assert.equal(draft.status, "draft");
  assert.deepEqual(draft.deliveryErrors, []);
  const armed = await api("GET", "/v1/messaging/messages/model-armed");
  assert.deepEqual(armed.deliveryErrors, []);
  pass("delivery errors default to an empty list");

  // 2. The SMS channel's own wording for a target of another channel.
  const wrong = await api("POST", "/v1/messaging/messages/sms", {
    json: { messageId: "model-wrong", content: "Wrong channel", targets: ["model-email"] },
    status: 400,
  });
  assert.equal(wrong.type, "message_target_not_sms");
  assert.equal(wrong.message, "Message with the target ID is not an SMS target.");
  pass("sms target type error uses the reference description");

  // 3. Only an imported schedule document arms dispatch.
  const rows = await db
    .prepare(
      "SELECT id, dispatch_due_at_ms AS due FROM platform_messaging_messages WHERE project_id=? AND id IN ('model-overdue','model-armed') ORDER BY id",
    )
    .bind(project)
    .all();
  assert.deepEqual(
    rows.results.map((row) => [row.id, row.due]),
    [
      ["model-armed", Date.parse("2099-01-02T12:00:00.000+00:00")],
      ["model-overdue", null],
    ],
  );
  const overdueUpdate = await api("PATCH", "/v1/messaging/messages/sms/model-overdue", {
    json: { draft: true },
    status: 400,
  });
  assert.equal(overdueUpdate.type, "message_already_scheduled");
  assert.equal(overdueUpdate.message, "Message with the requested ID has already been scheduled for delivery.");
  const overdueDelete = await api("DELETE", "/v1/messaging/messages/model-overdue", { status: 400 });
  assert.equal(overdueDelete.type, "message_already_scheduled");
  const kept = await api("GET", "/v1/messaging/messages/model-overdue");
  assert.equal(kept.status, "scheduled");
  pass("an overdue message without a schedule document stays scheduled");

  await runtime.dispose();
  console.log(`\n${passed.length} scenarios passed`);
} catch (error) {
  await runtime.dispose().catch(() => {});
  throw error;
}
