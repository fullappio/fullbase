// Messaging delivery hardening proof.
//
// Run from the repository root after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   node crates/fullboard/migration/fixtures/messaging-delivery-hardening-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-messaging-hardening-state
//
// The optional persistence directory defaults to a fresh temporary directory. The proof
// applies crates/fullboard/worker/migrations itself, boots Miniflare against local D1 and the
// EVENTS queue only, and never contacts a network or a third-party service.
//
// It covers the six delivery invariants the dispatch pipeline must keep:
//
//   * scheduled dispatch waits for its due instant, then Cron prepares and sends it;
//   * one provider refusal fails only its recipient (partial success keeps its delivered total);
//   * replaying a wake after a lost acknowledgement reuses the publication and never re-sends;
//   * the transport quota still refuses an over-limit SUBSCRIBE without failing the message;
//   * terminal status needs publication evidence: a removed publication is a failure, not `sent`;
//   * two projects that reuse a message id never share recipients, publications or ledgers.
//
// Set FULLBOARD_PROOF_NETWORK=1 to add the queued provider cases (mock email through the
// outbound fixture): a quota refusal retried to success, the five-attempt retry cap, and a
// partial provider failure. They need a bundle with the network adapters and an outbound
// worker; the default native path needs neither.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node messaging-delivery-hardening-proof.mjs <worker bundle> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const migrations = new URL("../../worker/migrations/", import.meta.url);
const bundleDirectory = resolve(bundle);
const tenant = "proof-delivery-a";
const other = "proof-delivery-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "messaging-delivery-hardening-proof:" + scenario, status: "passed" });
const networkProof = process.env.FULLBOARD_PROOF_NETWORK === "1";
const networkAttempts = new Map();
let outboundRequests = 0;

const providerAnswer = async (request) => {
  outboundRequests += 1;
  const url = new URL(request.url);
  if (url.pathname !== "/mock") {
    return new Response("Outbound traffic disabled", { status: 503 });
  }
  const body = await request.json().catch(() => ({}));
  const to = typeof body.to === "string" ? body.to : Array.isArray(body.to) ? String(body.to[0] ?? "") : "";
  const attempt = (networkAttempts.get(to) ?? 0) + 1;
  networkAttempts.set(to, attempt);
  if (to === "quota@example.test" && attempt === 1) {
    return Response.json({ message: "quota exceeded for this provider" }, { status: 400 });
  }
  if (to === "quota-terminal@example.test") {
    return Response.json({ message: "quota exceeded for this provider" }, { status: 400 });
  }
  if (to === "bad@example.test") {
    return Response.json({ message: "invalid recipient" }, { status: 400 });
  }
  return Response.json({ id: "receipt-" + to.replace(/[^a-z0-9]+/gi, "-") });
};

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
    queueProducers: { EVENTS: "messaging-hardening-events" },
    queueConsumers: { "messaging-hardening-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      _APP_OPENSSL_KEY_V1: "synthetic-messaging-hardening-fixture-key",
      _APP_ENV: "development",
      _APP_MESSAGING_DELIVERY_RETRY_MS: "0",
      _APP_LIMIT_MQTT_CONNECTIONS: "2",
      _APP_LIMIT_MQTT_FILTERS: "1",
    },
    outboundService: providerAnswer,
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
  const count = async (sql, ...values) => (await get(sql, ...values)).total;

  const user = (id, targets = [], project = tenant) =>
    statement(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
      project,
      id,
      JSON.stringify({ name: id, targets }),
    );
  const target = (id, providerId = "native") => ({
    $id: id,
    providerType: "push",
    providerId,
    identifier: "synthetic-" + id,
    expired: false,
  });
  const emailTarget = (id, identifier, providerId = "mock-email") => ({
    $id: id,
    providerType: "email",
    providerId,
    identifier,
    expired: false,
  });
  const provider = (id, name, channel, sequence, project = tenant, options = {}) =>
    statement(
      "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,1,?,?,?)",
      project,
      id,
      sequence,
      name,
      name,
      channel,
      JSON.stringify(options),
      stamp,
      stamp,
    );

  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?),(?)", tenant, other),
    provider("native", "appwrite", "push", 1),
    provider("native", "appwrite", "push", 1, other),
    provider("mock-email", "mock", "email", 2, tenant, { endpoint: "http://127.0.0.1:9901/mock" }),
    user("sched", [target("sched")]),
    user("partial-ok", [target("partial-ok")]),
    user("partial-gone", [target("partial-gone")]),
    user("retry", [target("retry")]),
    user("overlap"),
    user("lost", [target("lost")]),
    user("evidence", [target("evidence")]),
    user("owner-a", [target("owner-a")]),
    user("owner-b", [target("owner-b")], other),
    user("quota"),
    user("network-quota", [emailTarget("network-quota", "quota@example.test")]),
    user("network-quota-terminal", [emailTarget("network-quota-terminal", "quota-terminal@example.test")]),
    user("network-good", [emailTarget("network-good", "good@example.test")]),
    user("network-bad", [emailTarget("network-bad", "bad@example.test")]),
    statement(
      "INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      tenant,
      "broadcast",
      "Broadcast",
      stamp,
      stamp,
    ),
  ]);

  const messageRow = (project, id) =>
    get(
      "SELECT status,CAST(sequence AS TEXT) AS sequence,revision,delivered_total,delivery_errors,delivered_at,provider_terms,dispatch_due_at_ms AS due FROM platform_messaging_messages WHERE (project_id,id)=(?,?)",
      project,
      id,
    );
  const planRow = (project, id) =>
    get(
      "SELECT phase,cursor,revision FROM platform_messaging_delivery_plans WHERE (project_id,message_id)=(?,?)",
      project,
      id,
    );
  const publications = (project, id) =>
    statement(
      "SELECT wire_topic,delivery_key,ledger_id,payload FROM platform_messaging_mqtt_publications WHERE (project_id,message_id)=(?,?) ORDER BY wire_topic",
      project,
      id,
    ).all();
  const ledger = (project, id) =>
    statement(
      "SELECT topic_id,topic_sequence,delivery_sequence,message_id,payload FROM platform_messaging_push_ledger WHERE (project_id,message_id)=(?,?) ORDER BY topic_id",
      project,
      id,
    ).all();
  const recipients = (project, id) =>
    statement(
      "SELECT delivery_key,destination,kind,mode,mqtt_state,mqtt_error FROM platform_messaging_delivery_recipients WHERE (project_id,message_id)=(?,?) ORDER BY delivery_key",
      project,
      id,
    ).all();

  const newMessage = async (
    id,
    users,
    { project = tenant, status = "processing", due = Date.now(), data, channel = "push" } = {},
  ) => {
    await statement(
      "INSERT INTO platform_messaging_messages(project_id,id,created_at,updated_at,provider_type,status,data,users,dispatch_due_at_ms) VALUES(?,?,?,?, ?, ?, ?, ?, ?)",
      project,
      id,
      stamp,
      stamp,
      channel,
      status,
      JSON.stringify(data ?? (channel === "push" ? { title: "Delivery hardening", body: id } : { subject: id, content: id })),
      JSON.stringify(users),
      due,
    ).run();
    return (await messageRow(project, id)).sequence;
  };

  // Stage the state a completed planning pass leaves behind. Delivery tests start from a
  // ready plan so a mutation between planning and delivery is deterministic.
  const seedReadyPlan = async (project, id, destinations, { sequence } = {}) => {
    await statement(
      "INSERT INTO platform_messaging_delivery_plans(project_id,message_id,message_sequence,default_provider_id,default_provider_sequence,default_provider,appwrite_provider_id,appwrite_provider_sequence,phase,cursor,revision,touched_at_ms) VALUES(?,?,?,'native',1,'appwrite','native',1,'ready','',1,?)",
      project,
      id,
      sequence,
      Date.now(),
    ).run();
    for (const destination of destinations) {
      const user = destination.startsWith("users/") ? destination.slice(6) : "";
      const key = JSON.stringify(["mqtt-user", destination]);
      await statement(
        "INSERT INTO platform_messaging_delivery_recipients(project_id,message_id,message_sequence,kind,source,destination,provider_id,provider_sequence,provider,user_id,topic_id,mode,delivery_key) VALUES(?,?,?, 'mqtt-user', 'users', ?, 'native', 1, 'appwrite', ?, '', 'full', ?)",
        project,
        id,
        sequence,
        destination,
        user,
        key,
      ).run();
    }
    return planRow(project, id);
  };

  const wake = (project, id, sequence) => ({
    id: "",
    message_plan: { project_id: project, message_id: id, message_sequence: String(sequence) },
  });
  const sendWake = async (project, id) => {
    const message = await messageRow(project, id);
    await queue.send(wake(project, id, message.sequence));
  };
  async function until(read, label, timeout = 30_000) {
    const deadline = Date.now() + timeout;
    do {
      const value = await read();
      if (value) return value;
      await wait(50);
    } while (Date.now() < deadline);
    throw new Error("Timed out waiting for " + label);
  }
  const terminal = (project, id) =>
    until(async () => {
      const message = await messageRow(project, id);
      return message && ["sent", "failed"].includes(message.status) ? message : null;
    }, "a terminal status for " + id);

  // ---------------------------------------------------------------------------
  // Scheduled dispatch waits for the due instant, then Cron announces it.
  // ---------------------------------------------------------------------------
  const scheduledDue = Date.now() + 3_000;
  await newMessage("scheduled", ["sched"], { status: "scheduled", due: scheduledDue });
  await sendWake(tenant, "scheduled");
  await wait(400);
  assert.equal((await messageRow(tenant, "scheduled")).status, "scheduled", "an early wake did not claim the message");
  assert.equal(await planRow(tenant, "scheduled"), null, "an early wake did not create a delivery plan");
  await wait(Math.max(0, scheduledDue - Date.now()) + 150);
  assert.equal((await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" })).outcome, "ok");
  const scheduled = await terminal(tenant, "scheduled");
  assert.equal(scheduled.status, "sent");
  assert.equal(scheduled.delivered_total, 1);
  assert.equal(scheduled.due, null);
  assert.deepEqual(JSON.parse(scheduled.delivery_errors), []);
  assert.ok(Number.isFinite(Date.parse(scheduled.delivered_at)));
  assert.equal((await planRow(tenant, "scheduled")).phase, "ready");
  assert.equal((await publications(tenant, "scheduled")).results.length, 1);
  passed("scheduled_dispatch");

  // ---------------------------------------------------------------------------
  // Partial provider failure: one refused recipient fails the message, the other
  // recipient still counts as delivered and keeps its publication.
  // ---------------------------------------------------------------------------
  const partialSequence = await newMessage("partial", ["partial-ok", "partial-gone"]);
  await seedReadyPlan(tenant, "partial", ["users/partial-ok", "users/partial-gone"], { sequence: partialSequence });
  await statement("DELETE FROM platform_users WHERE (project_id,id)=(?,?)", tenant, "partial-gone").run();
  await sendWake(tenant, "partial");
  const partial = await terminal(tenant, "partial");
  assert.equal(partial.status, "failed");
  assert.equal(partial.delivered_total, 1);
  const partialErrors = JSON.parse(partial.delivery_errors);
  assert.equal(partialErrors.length, 1);
  assert.match(partialErrors[0], /users\/partial-gone/);
  assert.match(partialErrors[0], /push recipient no longer exists/);
  const partialRecipients = (await recipients(tenant, "partial")).results;
  assert.deepEqual(
    partialRecipients.map((row) => [row.destination, row.mqtt_state]),
    [
      ["users/partial-gone", "failed"],
      ["users/partial-ok", "recorded"],
    ],
  );
  assert.deepEqual(
    (await publications(tenant, "partial")).results.map((row) => row.wire_topic),
    ["users/partial-ok"],
  );
  passed("partial_provider_failure");

  if (networkProof) {
    // ---------------------------------------------------------------------------
    // Network provider quota: a 400 answer whose wording says the quota is
    // exhausted is retried (the reference retry vocabulary), and the second
    // provider answer is the delivery evidence. A permanent 400 stays terminal
    // on the first answer.
    // ---------------------------------------------------------------------------
    await newMessage("network-quota", ["network-quota"], {
      channel: "email", data: { subject: "Quota", content: "Quota retry" },
    });
    await sendWake(tenant, "network-quota");
    const networkQuota = await terminal(tenant, "network-quota");
    assert.equal(networkQuota.status, "sent");
    assert.equal(networkQuota.delivered_total, 1);
    assert.deepEqual(JSON.parse(networkQuota.delivery_errors), []);
    assert.equal(networkAttempts.get("quota@example.test"), 2, "a quota refusal was not retried");
    const networkQuotaRow = await get(
      "SELECT mqtt_state,mqtt_error FROM platform_messaging_delivery_recipients WHERE (project_id,message_id)=(?,?)",
      tenant,
      "network-quota",
    );
    assert.equal(networkQuotaRow.mqtt_state, "recorded");
    assert.equal(JSON.parse(networkQuotaRow.mqtt_error).id, "receipt-quota-example-test");
    passed("network_quota_retry");

    await newMessage("network-quota-terminal", ["network-quota-terminal"], {
      channel: "email", data: { subject: "Quota terminal", content: "Quota terminal" },
    });
    await sendWake(tenant, "network-quota-terminal");
    const networkQuotaTerminal = await terminal(tenant, "network-quota-terminal");
    assert.equal(networkQuotaTerminal.status, "failed");
    assert.equal(networkQuotaTerminal.delivered_total, 0);
    assert.equal(networkAttempts.get("quota-terminal@example.test"), 5, "the retry cap was not five attempts");
    assert.equal(JSON.parse(networkQuotaTerminal.delivery_errors).length, 1);
    assert.match(JSON.parse(networkQuotaTerminal.delivery_errors)[0], /quota exceeded/);
    passed("network_quota_terminal");

    await newMessage("network-partial", ["network-good", "network-bad"], {
      channel: "email", data: { subject: "Partial", content: "Partial network" },
    });
    await sendWake(tenant, "network-partial");
    const networkPartial = await terminal(tenant, "network-partial");
    assert.equal(networkPartial.status, "failed");
    assert.equal(networkPartial.delivered_total, 1);
    assert.equal(JSON.parse(networkPartial.delivery_errors).length, 1);
    assert.match(JSON.parse(networkPartial.delivery_errors)[0], /bad@example\.test/);
    assert.match(JSON.parse(networkPartial.delivery_errors)[0], /invalid recipient/);
    assert.deepEqual(
      (await recipients(tenant, "network-partial")).results.map((row) => [row.destination, row.mqtt_state]),
      [
        ["bad@example.test", "failed"],
        ["good@example.test", "recorded"],
      ],
    );
    assert.equal(networkAttempts.get("bad@example.test"), 1, "an invalid recipient was retried");
    assert.equal(networkAttempts.get("good@example.test"), 1);
    assert.ok(outboundRequests >= 4);
    passed("network_partial_provider_failure");

  }

  // ---------------------------------------------------------------------------
  // Retry with idempotence: duplicate queue deliveries and a lost acknowledgement
  // never create a second publication for the same recipient.
  // ---------------------------------------------------------------------------
  const retrySequence = await newMessage("retry", ["retry"]);
  await seedReadyPlan(tenant, "retry", ["users/retry"], { sequence: retrySequence });
  const retryWake = wake(tenant, "retry", retrySequence);
  await queue.sendBatch([{ body: retryWake }, { body: retryWake }]);
  const retried = await terminal(tenant, "retry");
  assert.equal(retried.status, "sent");
  assert.equal(retried.delivered_total, 1);
  assert.equal((await publications(tenant, "retry")).results.length, 1);
  assert.equal((await ledger(tenant, "retry")).results.length, 1);
  const retriedRevision = retried.revision;
  const retriedTopic = await get(
    "SELECT delivery_sequence FROM platform_messaging_topics WHERE (project_id,id)=(?,?)",
    tenant,
    createHash("md5").update("users/retry").digest("hex"),
  );
  assert.equal(retriedTopic.delivery_sequence, 1);
  await queue.sendBatch([{ body: retryWake }, { body: retryWake }]);
  await wait(500);
  assert.equal((await messageRow(tenant, "retry")).revision, retriedRevision, "a duplicate terminal wake changed the message");
  assert.equal((await publications(tenant, "retry")).results.length, 1);
  assert.equal(
    (await get(
      "SELECT delivery_sequence FROM platform_messaging_topics WHERE (project_id,id)=(?,?)",
      tenant,
      createHash("md5").update("users/retry").digest("hex"),
    )).delivery_sequence,
    1,
    "a duplicate retry advanced the topic delivery sequence",
  );

  // Lost acknowledgement: the publication exists but the recipient and summary were not
  // updated. The retry must resolve the existing publication instead of publishing again.
  const lostSequence = await newMessage("lost", ["lost"]);
  await seedReadyPlan(tenant, "lost", ["users/lost"], { sequence: lostSequence });
  await sendWake(tenant, "lost");
  assert.equal((await terminal(tenant, "lost")).status, "sent");
  const lostPublication = (await publications(tenant, "lost")).results;
  await statement(
    "UPDATE platform_messaging_delivery_recipients SET mqtt_state='pending',mqtt_error=NULL WHERE (project_id,message_id,destination)=(?,?,?)",
    tenant,
    "lost",
    "users/lost",
  ).run();
  await statement(
    "UPDATE platform_messaging_messages SET status='processing',delivered_at=NULL,delivered_total=0,delivery_errors=NULL,provider_terms='' WHERE (project_id,id)=(?,?)",
    tenant,
    "lost",
  ).run();
  await sendWake(tenant, "lost");
  const recovered = await terminal(tenant, "lost");
  assert.equal(recovered.status, "sent");
  assert.equal(recovered.delivered_total, 1);
  assert.deepEqual(JSON.parse(recovered.delivery_errors), []);
  assert.deepEqual((await publications(tenant, "lost")).results, lostPublication, "the lost-ack retry republished");

  // Overlapping audience forms (a user also named as a target, or a pre-upgrade plan that kept
  // the source and provider in the delivery key) share one wire destination. They must still
  // produce exactly one publication and one delivered recipient.
  const overlapSequence = await newMessage("overlap", ["overlap"]);
  await seedReadyPlan(tenant, "overlap", ["users/overlap"], { sequence: overlapSequence });
  await statement(
    "INSERT INTO platform_messaging_delivery_recipients(project_id,message_id,message_sequence,kind,source,destination,provider_id,provider_sequence,provider,user_id,topic_id,mode,delivery_key) VALUES(?,?,?, 'mqtt-user', 'targets', 'users/overlap', 'native', 1, 'appwrite', 'overlap', '', 'full', ?)",
    tenant,
    "overlap",
    overlapSequence,
    JSON.stringify(["mqtt-user", "users/overlap", "targets"]),
  ).run();
  await sendWake(tenant, "overlap");
  const overlapped = await terminal(tenant, "overlap");
  assert.equal(overlapped.status, "sent");
  assert.equal(overlapped.delivered_total, 1);
  assert.equal((await publications(tenant, "overlap")).results.length, 1, "one wire destination was published twice");
  assert.deepEqual(
    (await recipients(tenant, "overlap")).results.map((row) => row.mqtt_state),
    ["recorded", "recorded"],
  );
  passed("retry_idempotence_and_lost_ack");

  // ---------------------------------------------------------------------------
  // Terminal status needs evidence. Removing the publication after the recipient
  // was marked recorded must fail the message, never report it as sent.
  // ---------------------------------------------------------------------------
  const evidenceSequence = await newMessage("evidence", ["evidence"]);
  await seedReadyPlan(tenant, "evidence", ["users/evidence"], { sequence: evidenceSequence });
  await sendWake(tenant, "evidence");
  assert.equal((await terminal(tenant, "evidence")).status, "sent");
  await statement("DELETE FROM platform_messaging_mqtt_publications WHERE (project_id,message_id)=(?,?)", tenant, "evidence").run();
  await statement(
    "UPDATE platform_messaging_messages SET status='processing',delivered_at=NULL,delivered_total=0,delivery_errors=NULL,provider_terms='' WHERE (project_id,id)=(?,?)",
    tenant,
    "evidence",
  ).run();
  await sendWake(tenant, "evidence");
  const unproven = await terminal(tenant, "evidence");
  assert.equal(unproven.status, "failed");
  assert.equal(unproven.delivered_total, 0);
  assert.equal(JSON.parse(unproven.delivery_errors).length, 1);
  assert.match(JSON.parse(unproven.delivery_errors)[0], /delivery publication is missing/);
  assert.equal(unproven.provider_terms, "appwrite appwrite push");
  passed("terminal_status_requires_evidence");

  // ---------------------------------------------------------------------------
  // Cross-project isolation: the same message id in two projects keeps separate
  // plans, recipients, publications and push ledgers.
  // ---------------------------------------------------------------------------
  const sharedA = await newMessage("shared", ["owner-a"]);
  const sharedB = await newMessage("shared", ["owner-b"], { project: other });
  await seedReadyPlan(tenant, "shared", ["users/owner-a"], { sequence: sharedA });
  await seedReadyPlan(other, "shared", ["users/owner-b"], { sequence: sharedB });
  await sendWake(tenant, "shared");
  assert.equal((await terminal(tenant, "shared")).status, "sent");
  const isolated = await messageRow(other, "shared");
  assert.equal(isolated.status, "processing", "the tenant wake finalized the other project");
  assert.equal((await publications(other, "shared")).results.length, 0);
  assert.equal((await ledger(other, "shared")).results.length, 0);
  await sendWake(other, "shared");
  assert.equal((await terminal(other, "shared")).status, "sent");
  assert.deepEqual(
    (await publications(tenant, "shared")).results.map((row) => [row.wire_topic]),
    [["users/owner-a"]],
  );
  assert.deepEqual(
    (await publications(other, "shared")).results.map((row) => [row.wire_topic]),
    [["users/owner-b"]],
  );
  assert.equal(
    await count(
      "SELECT count(*) AS total FROM platform_messaging_mqtt_publications WHERE project_id=? AND message_id='shared' AND wire_topic='users/owner-b'",
      tenant,
    ),
    0,
  );
  assert.equal(
    await count(
      "SELECT count(*) AS total FROM platform_messaging_push_ledger WHERE project_id=? AND message_id='shared' AND topic_id=?",
      tenant,
      createHash("md5").update("users/owner-b").digest("hex"),
    ),
    0,
    "the other project's push ledger leaked into the tenant",
  );
  passed("cross_project_isolation");

  // ---------------------------------------------------------------------------
  // Quota refusal: the MQTT transport refuses an over-limit SUBSCRIBE and closes
  // the connection with 0x97; the message already accepted by the publication
  // ledger still reaches its terminal status.
  // ---------------------------------------------------------------------------
  const quotaSecret = "messaging-hardening-quota-session";
  await statement(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    tenant,
    "quota",
    "quota-session",
    createHash("sha256").update(quotaSecret).digest("hex"),
    Date.now(),
    Date.now() + 120_000,
  ).run();
  const credential = Buffer.from(JSON.stringify({ id: "quota", secret: quotaSecret })).toString("base64");

  const text = (value) => {
    const content = Buffer.from(value);
    return Buffer.concat([Buffer.from([content.length >>> 8, content.length & 255]), content]);
  };
  const remaining = (value) => {
    const digits = [];
    do {
      const digit = value & 127;
      value >>>= 7;
      digits.push(digit | (value > 0 ? 128 : 0));
    } while (value > 0);
    return digits;
  };
  const pack = (header, ...values) => {
    const body = Buffer.concat(values.map((value) => Buffer.from(value)));
    return Buffer.concat([Buffer.from([header, ...remaining(body.length)]), body]);
  };
  const connectFrame = () => {
    const properties = Buffer.concat([
      Buffer.from([0x26]),
      text("projectId"),
      text(tenant),
      Buffer.from([0x15]),
      text("appwrite-session"),
      Buffer.from([0x16]),
      text(credential),
    ]);
    return pack(0x10, text("MQTT"), [5, 2, 0, 60, ...remaining(properties.length)], properties, text("quota-client"));
  };
  const disconnect = (reason, diagnostic) => {
    const properties = Buffer.concat([Buffer.from([0x1f]), text(diagnostic)]);
    return pack(0xe0, [reason, ...remaining(properties.length)], properties);
  };
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1/mqtt", {
    headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "mqtt" },
  });
  assert.equal(response.status, 101);
  assert.equal(response.headers.get("Sec-WebSocket-Protocol"), "mqtt");
  const socket = response.webSocket;
  assert.ok(socket);
  const inbox = [];
  socket.addEventListener("message", (event) => inbox.push(Buffer.from(event.data)));
  socket.accept();
  const receive = async (type) => {
    const deadline = Date.now() + 10_000;
    do {
      const frame = inbox.shift();
      if (frame) {
        assert.equal(frame[0] >> 4, type, "unexpected MQTT packet");
        return frame;
      }
      await wait(25);
    } while (Date.now() < deadline);
    throw new Error("MQTT packet was not received: " + type);
  };
  const send = (bytes) => socket.send(bytes);
  await send(connectFrame());
  const connack = await receive(2);
  assert.equal(connack[0] >> 4, 2);
  assert.equal(connack[3], 0, "the quota fixture CONNECT was refused");
  await send(pack(0x82, [0, 1, 0], text("broadcast"), [1], text("users/quota"), [1]));
  assert.deepEqual(
    await receive(14),
    disconnect(0x97, "SUBSCRIBE must contain at most 1 topic filters."),
    "the over-limit SUBSCRIBE was not refused",
  );
  socket.close(1000);

  const quotaMessage = await newMessage("quota", ["quota"]);
  await seedReadyPlan(tenant, "quota", ["users/quota"], { sequence: quotaMessage });
  await sendWake(tenant, "quota");
  const quotaDelivery = await terminal(tenant, "quota");
  assert.equal(quotaDelivery.status, "sent");
  assert.equal(quotaDelivery.delivered_total, 1);
  passed("transport_quota_refusal");

  process.stdout.write(
    JSON.stringify({
      suite: "messaging-delivery-hardening-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}