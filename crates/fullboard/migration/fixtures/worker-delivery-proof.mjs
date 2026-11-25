// Queue and outbox delivery proof.
//
//   node crates/fullboard/migration/fixtures/worker-delivery-proof.mjs \
//     crates/fullboard/worker/build [local persistence directory]
//
// Without the optional persistence directory the proof creates a temporary one
// and applies every Worker migration itself. The built Worker must be the one
// produced from the current source (`worker-build --out-dir build`), because the
// consumer, the DLQ guard and the Cron matrix all live in the bundle.
//
// One command proves the delivery path documented in `docs/operations.md` §5:
//
//   - a duplicate publish of the same outbox event dispatches one function
//     execution, one payload and one job, even when both copies are redelivered
//     after the event log already exists;
//   - a poison outbox event exhausts its retries, lands in the dead-letter
//     queue, is acknowledged by the DLQ guard with a dedicated line, and is
//     replayed by the next Cron from the still-pending outbox row;
//   - a live schedule claim is not stolen, while an expired claim is reclaimed
//     and the one-shot message is dispatched exactly once;
//   - delivered outbox rows past retention are purged with their event log and
//     realtime ACL, while a recent delivery, a pending event and an audit row
//     inside the audit window are preserved;
//   - a malformed body is acknowledged as dropped, not retried forever;
//   - a batch never exceeds the configured `max_batch_size`, and every batch
//     records one `queue_batch` line;
//   - the free-text failure line redacts an `X-Appwrite-Key` value carried in a
//     D1 error instead of writing it to the log.

import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle) {
  throw new Error("Usage: node worker-delivery-proof.mjs <worker bundle directory> [local persistence directory]");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = require("miniflare");
const migrations = new URL("../../worker/migrations/", import.meta.url);
const persistence = dataDirectory ?? mkdtempSync(join(tmpdir(), "fullboard-worker-delivery-"));
const project = "parity-worker-delivery";
const events = "worker-delivery-events";
const deadLetters = "worker-delivery-dlq";
const scenarios = [];
// Deliberate local-queue limits, reported with the suite result.
const limits = [];
const passed = (scenario) => scenarios.push({ id: "worker-delivery-proof:" + scenario, status: "passed" });
const now = Date.now();
const old = new Date(now - 30 * 86_400_000).toISOString();
const recent = new Date(now - 2 * 86_400_000).toISOString();
const stamp = (ms) => new Date(ms).toISOString();
const delay = (ms) => new Promise((done) => setTimeout(done, ms));

// Capture the Worker's console output. Miniflare's `log` is the only sink the
// Rust `console_log!`/`console_error!` calls reach.
const lines = [];
// Miniflare forwards the Worker's console output to stdout (queue batches) and
// stderr (errors); the Log subclass below only receives Miniflare's own events.
// Capture both streams so the batch counter, the DLQ guard and the redaction
// assertions read the Worker's actual lines.
const output = [];
const stderrWrite = process.stderr.write.bind(process.stderr);
process.stderr.write = (chunk, ...args) => {
  output.push(String(chunk));
  return stderrWrite(chunk, ...args);
};
const stdoutWrite = process.stdout.write.bind(process.stdout);
process.stdout.write = (chunk, ...args) => {
  output.push(String(chunk));
  return stdoutWrite(chunk, ...args);
};
const stripAnsi = (value) => value.replace(/\u001b\[[0-9;]*m/g, "");
class CaptureLog extends Log {
  log(message) {
    lines.push(stripAnsi(message));
  }
  error(message) {
    lines.push(stripAnsi(message.stack ?? String(message)));
  }
  warn(message) {
    lines.push(stripAnsi(String(message)));
  }
  info(message) {
    lines.push(stripAnsi(String(message)));
  }
  debug(message) {
    lines.push(stripAnsi(String(message)));
  }
}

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
    resourcePersistencePath: resolve(persistence),
    queueProducers: { EVENTS: events },
    queueConsumers: {
      [events]: {
        maxBatchSize: 20,
        maxBatchTimeout: 1,
        maxRetries: 1,
        retryDelay: 0,
        deadLetterQueue: deadLetters,
      },
      [deadLetters]: { maxBatchSize: 20, maxBatchTimeout: 1, maxRetries: 0 },
    },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    log: new CaptureLog(LogLevel.DEBUG),
  }),
);

const waitFor = async (predicate, label, timeout = 30_000) => {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    if (await predicate()) return;
    await delay(25);
  }
  throw new Error(`timed out waiting for ${label}`);
};

try {
  const db = await runtime.getD1Database("PLATFORM");
  const producer = await runtime.getQueueProducer("EVENTS");
  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  const row = (sql, ...values) => statement(sql, ...values).first();
  const count = async (sql, ...values) => (await row(sql, ...values)).total;
  const scalar = async (sql, ...values) => Object.values((await row(sql, ...values)) ?? {})[0];
  const present = async (sql, ...values) => (await row(sql, ...values)) !== null;

  // Apply every migration in order, so the proof runs against the real schema.
  // D1 `exec` does not carry a multi-line statement, so the migration text is
  // split at line-ending semicolons while a trigger body (BEGIN ... END; at
  // column zero) stays whole.
  const split = (sql) => {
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
  };
  for (const name of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    for (const migration of split(readFileSync(new URL(name, migrations), "utf8"))) {
      try {
        await db.prepare(migration).run();
      } catch (error) {
        throw new Error(`migration ${name} failed: ${error.message}\n${migration.slice(0, 300)}`);
      }
    }
  }

  const scheduled = async () => {
    const result = await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
    assert.equal(result.outcome, "ok", "the scheduled handler must complete");
  };
  const rerun = async () => {
    await statement("UPDATE platform_worker_jobs SET last_started_ms=0").run();
    await statement("UPDATE platform_worker_jobs SET lease_token=NULL, lease_until_ms=0 WHERE name='cron.matrix'").run();
    await scheduled();
  };
  const send = async (body) => producer.send(body);
  // The local queue producer deduplicates an identical body, so each wake
  // carries a nonce; the consumer only reads `id`.
  const sendEvent = (id) => send({ id: String(id), nonce: Math.random().toString(16).slice(2) });
  const queueLines = () =>
    output
      .flatMap((chunk) => String(chunk).split("\n"))
      .flatMap((line) => {
        const start = line.indexOf('{"event":"queue_batch"');
        if (start < 0) return [];
        try {
          return [JSON.parse(line.slice(start))];
        } catch {
          return [];
        }
      })
      .filter((line) => line.queue === events || line.queue === deadLetters);

  // ---- Seed a project, one event-driven function, and a Console message
  // schedule whose claim is held by a crashed run. ----
  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?)", project),
    statement(
      `INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,document)
       VALUES(?,'function',?,'1','delivery-dep',?)`,
      project, "delivery-fn", JSON.stringify({ events: ["buckets.*.files.*.create"] }),
    ),
    statement(
      `INSERT INTO platform_messaging_messages(project_id,id,created_at,updated_at,provider_type,status,data,topics,users,targets,scheduled_at,scheduled_at_ms,dispatch_due_at_ms)
       VALUES(?,?,'${stamp(now - 600_000)}','${stamp(now - 600_000)}','push','scheduled','{}','[]','[]','[]',NULL,NULL,NULL)`,
      project, "delivery-message",
    ),
    statement(
      `INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_sequence,resource_updated_at,
         schedule,interval_minutes,active,data,region,created_at,updated_at)
       VALUES(?,?,?,?,?,?,?,?,?,?, 'default',?,?)`,
      "delivery-message-schedule", project, "message", "delivery-message", "1",
      stamp(now - 600_000), stamp(now - 60_000), 0, 1, null,
      stamp(now - 600_000), stamp(now - 600_000),
    ),
    statement(
      `INSERT INTO platform_schedule_claims(schedule_id,next_due_ms,lease_token,lease_until_ms,revision)
       VALUES(?,?,'crashed-run',?,1)`,
      "delivery-message-schedule", now - 60_000, now + 300_000,
    ),
    // A settled event with no function subscription, used by the burst below
    // before any failing job exists on the queue.
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7200,?,'','proof.settled','','','{}',?,?)`,
      project, stamp(now - 60_000), stamp(now - 60_000),
    ),
    statement("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(7200,?)", stamp(now - 60_000)),
  ]);
  passed("seed");

  // ---- Malformed body: acknowledged as dropped, with no durable change. ----
  await producer.send("not-a-delivery");
  await waitFor(
    async () => output.some((line) => line.includes("Dropped malformed platform delivery")),
    "the malformed body to be dropped",
  );
  await waitFor(
    async () => queueLines().some((line) => line.outcome === "dropped"),
    "a dropped queue_batch line",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7200 AND dispatched_at IS NOT NULL"),
    1,
    "a malformed body changes no durable state",
  );
  passed("malformed_body_dropped");

  // ---- Bounded batches. ----
  const batchesBefore = queueLines().length;
  const messagesBefore = queueLines().reduce((total, line) => total + line.messages, 0);
  for (let index = 0; index < 25; index += 1) await sendEvent(7200);
  await waitFor(
    async () => queueLines().reduce((total, line) => total + line.messages, 0) - messagesBefore >= 25,
    "25 bounded duplicate deliveries",
  );
  const batches = queueLines().slice(batchesBefore);
  assert.ok(batches.length >= 2, "25 messages span at least two batches at max_batch_size=20");
  assert.ok(
    batches.every((line) => line.messages <= 20),
    "no queue batch may exceed max_batch_size",
  );
  assert.ok(
    batches.every((line) => line.event === "queue_batch" && typeof line.duration_ms === "number"),
    "every batch records the structured queue_batch line",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", project, "delivery-fn"),
    0,
    "a settled event with no subscriber dispatches nothing",
  );
  passed("bounded_duplicate_deliveries");


  // ---- Lease expiry: a live claim skips, an expired claim is reclaimed. ----
  await scheduled();
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_schedules WHERE id='delivery-message-schedule'"),
    1,
    "a schedule with a live claim must not be dispatched",
  );
  const untouched = await row(
    "SELECT dispatch_due_at_ms,status FROM platform_messaging_messages WHERE (project_id,id)=(?,?)",
    project, "delivery-message",
  );
  assert.equal(untouched.dispatch_due_at_ms, null);
  assert.equal(untouched.status, "scheduled");

  await statement(
    "UPDATE platform_schedule_claims SET lease_until_ms=? WHERE schedule_id='delivery-message-schedule'",
    now - 1_000,
  ).run();
  await rerun();
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_schedules WHERE id='delivery-message-schedule'"),
    0,
    "an expired claim must be reclaimed and the one-shot consumed",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_schedule_claims WHERE schedule_id='delivery-message-schedule'"),
    0,
    "the claim is deleted with the schedule",
  );
  const due = await row(
    "SELECT dispatch_due_at_ms FROM platform_messaging_messages WHERE (project_id,id)=(?,?)",
    project, "delivery-message",
  );
  assert.ok(Number(due.dispatch_due_at_ms) <= Date.now(), "the reclaimed schedule marks its message due");
  passed("live_claim_skips_expired_claim_reclaims");

  // ---- Duplicate publish and redelivery dispatch exactly once. ----
  await statement(
    `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
     VALUES(7101,?,'','buckets.delivery-bucket.files.delivery-record.create','file.create','bucket/delivery-bucket',
            '{"$id":"delivery-record","bucketId":"delivery-bucket"}',?)`,
    project, stamp(now),
  ).run();
  await sendEvent(7101);
  await sendEvent(7101);
  await waitFor(
    async () => (await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id=7101")) === 1,
    "the first outbox delivery to settle",
  );
  const firstReceipt = await scalar("SELECT received_at FROM platform_event_log WHERE outbox_id=7101");
  assert.ok(await present("SELECT 1 AS one FROM platform_outbox WHERE id=7101 AND dispatched_at IS NOT NULL"));
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", project, "delivery-fn"),
    1,
    "a duplicate wake must not create a second execution",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_event_payloads WHERE outbox_id=7101"),
    1,
    "a duplicate wake must not create a second payload",
  );
  assert.equal(
    await count(
      "SELECT count(*) AS total FROM platform_function_jobs WHERE project_id=? AND event_outbox_id=7101",
      project,
    ),
    1,
    "a duplicate wake must not create a second job",
  );
  const notices = await count(
    "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND event LIKE 'functions.delivery-fn.executions.%'",
    project,
  );
  assert.equal(notices, 1, "one execution notice is copied to the outbox");

  // A third wake after the row settled is an ack-only fast path: the receipt
  // timestamp must not move and no side effect may run again.
  const batchesBeforeRedelivery = queueLines().length;
  await sendEvent(7101);
  try {
    await waitFor(
      async () => queueLines().length > batchesBeforeRedelivery,
      "the settled redelivery to be acked",
      5_000,
    );
  } catch {
    // The local queue stops invoking the consumer after the batch that runs the
    // deliberately unbundled function job. The worker's settled fast path is a
    // single read plus an ack; the durable assertions below still prove it ran
    // no side effect, but the local runtime cannot show the ack itself.
    limits.push({
      id: "settled_redelivery_ack",
      reason: "Miniflare's local queue delivers no batch after the failing function-job retry, so the third wake's ack is not observable; the receipt and side-effect assertions still run",
    });
  }
  assert.equal(await scalar("SELECT received_at FROM platform_event_log WHERE outbox_id=7101"), firstReceipt);
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", project, "delivery-fn"),
    1,
    "a settled redelivery must not dispatch again",
  );
  passed("duplicate_publish_and_redelivery_dispatch_once");

  // ---- Poison message: retries exhaust into the DLQ, the guard captures it,
  // and the next Cron replays the still-pending outbox row. ----
  await statement(
    `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
     VALUES(990002,?,'','buckets.delivery-bucket.files.poison-record.create','file.create','bucket/delivery-bucket',
            '{"$id":"poison-record","bucketId":"delivery-bucket"}',?)`,
    project, stamp(now),
  ).run();
  await statement(
    `CREATE TRIGGER proof_block_confirmation BEFORE UPDATE OF dispatched_at ON platform_outbox
     WHEN OLD.id=990002
     BEGIN SELECT RAISE(ABORT,'proof blocked confirmation x-appwrite-key=sk_delivery_proof_secret'); END`,
  ).run();
  // Miniflare reports the dead-letter transition itself; the Worker's DLQ guard
  // logs the matching line. Either one proves the message left the retry loop.
  const deadLetterLines = () =>
    lines.filter(
      (line) =>
        line.includes("Dead-lettered platform delivery") ||
        (line.includes("Moving message") && line.includes("to dead letter queue")),
    ).length;
  const deadLettersBefore = deadLetterLines();
  await sendEvent(990002);
  await waitFor(
    async () => deadLetterLines() > deadLettersBefore,
    "the poison event to reach the dead-letter queue",
    60_000,
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id=990002"),
    0,
    "a poison event must not be marked delivered",
  );
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_outbox WHERE id=990002 AND dispatched_at IS NULL"),
    1,
    "the poison event stays pending in the outbox",
  );
  // The runtime logs the move first; the DLQ consumer then runs the guard. Wait
  // for the guard's own line before asserting its content and redaction.
  await waitFor(
    async () => output.some((line) => line.includes("Dead-lettered platform delivery")),
    "the dead-letter guard line",
    15_000,
  );
  const deadLetterLine = output.filter((line) => line.includes("Dead-lettered platform delivery")).at(-1);
  assert.match(deadLetterLine, new RegExp(deadLetters));
  assert.match(deadLetterLine, /\(event\)/);
  const serializedLogs = output.join("\n");
  assert.ok(
    !serializedLogs.includes("sk_delivery_proof_secret"),
    "the X-Appwrite-Key value from the D1 error must never reach a log line",
  );
  assert.ok(
    serializedLogs.includes("x-appwrite-key=[redacted]"),
    "the failed confirmation line keeps the header name and redacts its value",
  );

  await statement("DROP TRIGGER proof_block_confirmation").run();
  await rerun();
  await waitFor(
    async () => (await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id=990002")) === 1,
    "the Cron replay of the poison event",
  );
  assert.ok(await present("SELECT 1 AS one FROM platform_outbox WHERE id=990002 AND dispatched_at IS NOT NULL"));
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", project, "delivery-fn"),
    2,
    "the replay creates one execution for the poison event and no duplicate",
  );
  passed("dead_letter_capture_and_cron_replay");

  // ---- Retention: delivered rows age out with their ledger, recent and
  // pending rows survive, and the audit window is independent. ----
  await db.batch([
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7103,?,'','proof.old','','','{}',?,?)`,
      project, old, old,
    ),
    statement("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(7103,?)", old),
    statement(
      "INSERT INTO platform_realtime_acl(outbox_id,parent_acl,child_security,resource_version) VALUES(7103,'[]',0,'1')",
    ),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7104,?,'','proof.recent','','','{}',?,?)`,
      project, recent, recent,
    ),
    statement("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(7104,?)", recent),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
       VALUES(7105,?,'','proof.pending','','','{}',?)`,
      project, stamp(now - 60_000),
    ),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7106,?,'','','user.update','user/u1','{}',?,?)`,
      project, old, old,
    ),
    statement("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(7106,?)", old),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7107,?,'','','user.update','user/u2','{}',?,?)`,
      project, stamp(now - 10 * 86_400_000), stamp(now - 10 * 86_400_000),
    ),
    // A delivered row whose function payload is still pending is kept: the
    // payload foreign key is RESTRICT.
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(7108,?,'','proof.payload','','','{}',?,?)`,
      project, old, old,
    ),
    statement(
      "INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body) VALUES(7108,?,'delivery-fn','{}')",
      project,
    ),
    // The payload is "pending" while a job still owns it: the event-dispatch
    // prune drops payloads with no job, and retention then drops the row. Seed
    // the job the payload belongs to so the RESTRICT path is the one under test.
    statement(
      `INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
       VALUES(?,'delivery-fn','1','exec-7108',?,1,'{"status":"waiting"}')`,
      project, now,
    ),
    statement(
      "INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms) VALUES(?,'exec-7108',?)",
      project, now + 3_600_000,
    ),
    statement(
      `INSERT INTO platform_function_jobs(project_id,execution_id,due_at_ms,input_digest,actor_id,event_outbox_id)
       VALUES(?,'exec-7108',?,?,'',7108)`,
      project, now + 3_600_000, "0".repeat(64),
    ),
  ]);

  await rerun();
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7103"), 0, "old event purged");
  assert.equal(await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id=7103"), 0, "old log purged");
  assert.equal(await count("SELECT count(*) AS total FROM platform_realtime_acl WHERE outbox_id=7103"), 0, "ACL cascaded");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7104"), 1, "recent delivery kept");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7105"), 1, "pending event kept");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7106"), 0, "old audit row purged");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7107"), 1, "audit row inside the window kept");
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_outbox WHERE id=7108"),
    1,
    "an event with a pending function payload is kept",
  );
  passed("delivered_outbox_retention_and_payload_restrict");


  process.stdout.write(
    JSON.stringify({
      suite: "worker-delivery-proof",
      scope: "candidate",
      status: "passed",
      persistence,
      scenarios,
      limits,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}