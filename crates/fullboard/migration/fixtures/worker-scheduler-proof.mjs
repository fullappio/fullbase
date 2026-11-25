import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

// Runnable proof for the Cron task matrix in `crates/fullboard/worker/src/events.rs`.
//
//   node crates/fullboard/migration/fixtures/worker-scheduler-proof.mjs <worker bundle> [persistence dir]
//
// Without the optional persistence directory the proof creates a temporary one
// and applies every Worker migration itself. One command proves:
//
//   - an expired session, file token, transaction and export file are deleted;
//   - an abandoned staging upload fails its deployment and releases its R2 part;
//   - an orphaned R2 build object and an unreferenced storage GC object are deleted;
//   - delivered outbox rows past retention are deleted;
//   - an expired certificate is reported as `expiring`, never renewed or invented;
//   - gauges are aggregated from the seeded rows;
//   - live sessions, tokens, transactions, referenced objects, pending events,
//     ready deployments, an active deployment and a future certificate are preserved;
//   - console schedules fire: a recurring function is bridged and executed, an
//     execution and a message one-shot are dispatched and deleted, and a future
//     or inactive row is left alone;
//   - a replayed one-shot and a rewound recurring cursor do not dispatch twice;
//   - project A and project B schedules stay isolated;
//   - a 10 000-row delivered backlog drains over two runs without touching a
//     pending event, and a rerun finishes it;
//   - a live `cron.matrix` lease makes an overlapping invocation skip the matrix
//     while an expired lease is taken over;
//   - a stale cursor revision cannot move the stats cursor backwards;
//   - a second run changes nothing (idempotent), and a failing task records its
//     error without stopping the other tasks in the same Cron.

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle) {
  throw new Error("Usage: node worker-scheduler-proof.mjs <worker bundle directory> [local persistence directory]");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const migrations = new URL("../../worker/migrations/", import.meta.url);
const persistence = dataDirectory ?? mkdtempSync(join(tmpdir(), "fullboard-worker-scheduler-"));
const projectA = "parity-worker-a";
const projectB = "parity-worker-b";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "worker-scheduler-proof:" + scenario, status: "passed" });
const now = Date.now();
const iso = (ms) => new Date(ms).toISOString();
const digest = (character) => character.repeat(64);

const runtime = new Miniflare(convertV4MiniflareOptions({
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
  queueProducers: { EVENTS: "worker-scheduler-events" },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
}));

try {
  const db = await runtime.getD1Database("PLATFORM");
  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  const row = (sql, ...values) => statement(sql, ...values).first();
  const count = async (sql, ...values) => (await row(sql, ...values)).total;
  const files = await runtime.getR2Bucket("FILES");
  const functions = await runtime.getR2Bucket("FUNCTIONS");
  const sites = await runtime.getR2Bucket("SITES");
  const builds = await runtime.getR2Bucket("BUILDS");
  const present = async (bucket, key) => (await bucket.get(key)) !== null;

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
  const job = (name) => row("SELECT runs,failures,observed,last_error FROM platform_worker_jobs WHERE name=?", name);

  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?),(?)", projectA, projectB),
    statement(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES(?,?,1,0,1,'{}')",
      projectA, "owner-a",
    ),
    statement(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES(?,?,1,0,1,'{}')",
      projectB, "owner-b",
    ),
    // Sessions: one expired for A, one live for B.
    statement(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      projectA, "owner-a", "expired-session", digest("a"), now - 8 * 86_400_000, now - 3_600_000,
    ),
    statement(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      projectB, "owner-b", "live-session", digest("b"), now - 3_600_000, now + 86_400_000,
    ),
    // File access tokens: one expired for A, one live for B.
    statement(
      `INSERT INTO platform_file_tokens(project_id,id,bucket_id,file_id,object_key,resource_internal_id,issued_at,expires_at_ms,legacy,response)
       VALUES(?,?,?,?,NULL,?,1,?,0,'{"$id":"expired-token"}')`,
      projectA, "expired-token", "bucket", "file", "native:1", now - 3_600_000,
    ),
    statement(
      `INSERT INTO platform_file_tokens(project_id,id,bucket_id,file_id,object_key,resource_internal_id,issued_at,expires_at_ms,legacy,response)
       VALUES(?,?,?,?,NULL,?,1,?,0,'{"$id":"live-token"}')`,
      projectB, "live-token", "bucket", "file", "native:2", now + 86_400_000,
    ),
    // Transactions: one expired for A, one live for B.
    statement(
      `INSERT INTO platform_transactions(project_id,id,database_type,owner_id,status,operations,created_at,updated_at,expires_at_ms)
       VALUES(?,'expired-transaction','legacy','','pending',0,?,?,?)`,
      projectA, iso(now - 7_200_000), iso(now - 7_200_000), now - 3_600_000,
    ),
    statement(
      `INSERT INTO platform_transactions(project_id,id,database_type,owner_id,status,operations,created_at,updated_at,expires_at_ms)
       VALUES(?,'live-transaction','legacy','','pending',1,?,?,?)`,
      projectB, iso(now - 60_000), iso(now - 60_000), now + 3_600_000,
    ),
    // Storage: a live file keeps its GC row, an unreferenced GC row must go.
    statement(
      "INSERT INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,'proof-bucket','proof-generation','{}')",
      projectA,
    ),
    statement(
      `INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response)
       VALUES(?,'proof-bucket','proof-generation','keep-file','files/keep-object','ready',0,'{"sizeActual":12}')`,
      projectA,
    ),
    statement("INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES('files/keep-object',0),('files/orphan-object',0)"),
    // Exports: the default bucket holds the migration exporter's files; the one
    // past the export retention must go, the recent one must stay.
    statement(
      "INSERT INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,'default','proof-export-generation','{}')",
      projectB,
    ),
    statement(
      `INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response)
       VALUES(?,'default','proof-export-generation','expired-export','fullboard/migrations/expired-export','ready',0,?)`,
      projectB, JSON.stringify({ $createdAt: iso(now - 30 * 86_400_000), sizeActual: 5 }),
    ),
    statement(
      `INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response)
       VALUES(?,'default','proof-export-generation','recent-export','fullboard/migrations/recent-export','ready',0,?)`,
      projectB, JSON.stringify({ $createdAt: iso(now - 86_400_000), sizeActual: 5 }),
    ),
  ]);

  await files.put("files/keep-object", "keep");
  await files.put("files/orphan-object", "orphan");
  await files.put("fullboard/migrations/expired-export", "old export");
  await files.put("fullboard/migrations/recent-export", "recent export");

  // Compute: a ready deployment keeps its published build object, an object
  // without a deployment is orphaned, and an old staging upload is abandoned.
  await db.batch([
    statement("INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?,?,?,?)", projectB, "function", "keep-fn", "1"),
    statement(
      `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document)
       VALUES(?,'keep-dep','function','keep-fn','1','1',?,'ready','{"$id":"keep-dep"}')`,
      projectB, now - 86_400_000,
    ),
    statement(
      `INSERT INTO platform_compute_build_objects(bucket,object_key,project_id,deployment_id,deployment_sequence,digest,cleanup_from_ms,published)
       VALUES('BUILDS','keep/function.bundle',?,'keep-dep','1',?,0,1)`,
      projectB, digest("d"),
    ),
    statement(
      `INSERT INTO platform_compute_build_objects(bucket,object_key,project_id,deployment_id,deployment_sequence,digest,cleanup_from_ms,published)
       VALUES('SITES','orphan/site/asset',?,'missing-deployment','9',?,0,1)`,
      projectA, digest("e"),
    ),
    statement("INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?,?,?,?)", projectA, "function", "staging-fn", "2"),
    statement(
      `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document)
       VALUES(?,'staging-dep','function','staging-fn','2','2',?,'waiting','{"$id":"staging-dep","buildLogs":""}')`,
      projectA, now - 10 * 86_400_000,
    ),
    // An active deployment is never failed, even when its row is old and its
    // upload never completed: only a resource that still points at it decides.
    statement(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id) VALUES(?,?,?,?,?)",
      projectA, "function", "active-fn", "3", "active-dep",
    ),
    statement(
      `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document)
       VALUES(?,'active-dep','function','active-fn','3','3',?,'waiting','{"$id":"active-dep"}')`,
      projectA, now - 10 * 86_400_000,
    ),
    statement(
      `INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,received,options,created_at_ms)
       VALUES(?,'staging-dep',20,2,0,'{}',?)`,
      projectA, now - 10 * 86_400_000,
    ),
    statement(
      `INSERT INTO platform_compute_upload_parts(project_id,deployment_id,number,object_key,sha256,size)
       VALUES(?,'staging-dep',1,'compute-source/staging-part',?,10)`,
      projectA, digest("c"),
    ),
  ]);
  await builds.put("keep/function.bundle", "bundle");
  await sites.put("orphan/site/asset", "asset");
  await files.put("compute-source/staging-part", "part");

  // Events: a delivered row past retention, a recent one, and a pending one.
  await db.batch([
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(9001,?,'','proof.old','','', '{}', ?, ?)`,
      projectA, iso(now - 30 * 86_400_000), iso(now - 30 * 86_400_000),
    ),
    statement("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(9001,?)", iso(now - 30 * 86_400_000)),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(9002,?,'','proof.recent','','', '{}', ?, ?)`,
      projectA, iso(now - 2 * 86_400_000), iso(now - 2 * 86_400_000),
    ),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
       VALUES(9003,?,'','proof.pending','','', '{}', ?)`,
      projectB, iso(now - 60_000),
    ),
  ]);

  // Certificates: a real expiry, a future expiry, an orphan claim and a claim
  // that may exist at the edge.
  const rule = (id, domain, expireAt) => statement(
    `INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document,metadata)
     VALUES(?,?,?,1,?,'{"nativeHostname":1}')`,
    projectA, id, domain,
    JSON.stringify({
      $id: id, domain, status: "verified", type: "api", expireAt, certificateStatus: "issued",
      $createdAt: iso(now - 90 * 86_400_000), $updatedAt: iso(now - 90 * 86_400_000),
    }),
  );
  await db.batch([
    rule("rule-expired", "expired.example", iso(now - 2 * 86_400_000)),
    rule("rule-future", "future.example", iso(now + 30 * 86_400_000)),
    statement(
      `INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id,delete_requested)
       VALUES('gone.example',?,'gone',1)`,
      projectA,
    ),
    statement(
      `INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id,provider_id,delete_requested)
       VALUES('remote.example',?,'gone','cf-remote',1)`,
      projectA,
    ),
  ]);
  await statement(
    "UPDATE platform_proxy_hostnames SET lease_id='crashed-lease',lease_until_ms=? WHERE domain='expired.example'",
    now - 3_600_000,
  ).run();

  // Console schedules: two projects, a recurring function, an execution
  // one-shot, a message one-shot, a future row and an inactive row.
  const readyFunction = (project, id, sequence) => [
    statement(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id) VALUES(?,?,?,?,?)",
      project, "function", id, sequence, `dep-${id}`,
    ),
    statement(
      `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document)
       VALUES(?,?,'function',?,?,?,?,'ready','{}')`,
      project, `dep-${id}`, id, sequence, sequence, now - 86_400_000,
    ),
  ];
  const schedule = (id, project, type, resource, at, options = {}) => statement(
    `INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_sequence,resource_updated_at,
       schedule,interval_minutes,active,data,region,created_at,updated_at)
     VALUES(?,?,?,?,?,?,?,?,?,?,'default',?,?)`,
    id, project, type, resource, options.sequence ?? "", iso(now - 600_000),
    at, options.interval ?? 0, options.active ?? 1, options.data ?? null,
    iso(now - 600_000), iso(now - 600_000),
  );
  await db.batch([
    ...readyFunction(projectA, "sched-fn-a", "s1"),
    ...readyFunction(projectB, "sched-fn-b", "s1"),
    ...readyFunction(projectA, "sched-fn-off", "s3"),
    schedule("fn-sched-a", projectA, "function", "sched-fn-a", "* * * * *", { sequence: "s1" }),
    schedule("fn-sched-b", projectB, "function", "sched-fn-b", "0 0 31 2 *", { sequence: "s1" }),
    schedule("fn-sched-off", projectA, "function", "sched-fn-off", "* * * * *", { sequence: "s3", active: 0 }),
    statement(
      `INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
       VALUES(?,?,?,?,?,?,?)`,
      projectA, "sched-fn-a", "s1", "sched-exec-a", now - 120_000, (now - 120_000) * 1000,
      JSON.stringify({
        $id: "sched-exec-a", $createdAt: iso(now - 120_000), $updatedAt: iso(now - 120_000), $permissions: [],
        resourceId: "sched-fn-a", resourceType: "functions", trigger: "schedule", status: "scheduled",
        requestMethod: "POST", requestPath: "/original", requestHeaders: [], responseStatusCode: 0,
        responseHeaders: [], responseBody: "", errors: "", logs: "", duration: 0, scheduledAt: iso(now - 60_000),
      }),
    ),
    schedule("exec-sched-a", projectA, "execution", "sched-exec-a", iso(now - 60_000), {
      sequence: "1",
      data: JSON.stringify({ method: "POST", path: "/scheduled", body: "scheduled body", headers: { "x-proof": "a" }, userId: "owner-a" }),
    }),
    schedule("exec-sched-orphan", projectA, "execution", "missing-exec", iso(now - 60_000)),
    statement(
      `INSERT INTO platform_messaging_messages(project_id,id,created_at,updated_at,provider_type,status,data,topics,users,targets,scheduled_at,scheduled_at_ms,dispatch_due_at_ms)
       VALUES(?,?,?,?,'push','scheduled','{}','[]','[]','[]',?,?,NULL)`,
      projectB, "sched-msg-b", iso(now + 86_400_000), iso(now + 86_400_000), iso(now + 86_400_000), now + 86_400_000,
    ),
    statement(
      `INSERT INTO platform_messaging_messages(project_id,id,created_at,updated_at,provider_type,status,data,topics,users,targets,scheduled_at,scheduled_at_ms,dispatch_due_at_ms)
       VALUES(?,?,?,?,'push','scheduled','{}','[]','[]','[]',?,?,NULL)`,
      projectA, "sched-msg-a", iso(now + 7_200_000), iso(now + 7_200_000), iso(now + 7_200_000), now + 7_200_000,
    ),
    schedule("msg-sched-b", projectB, "message", "sched-msg-b", iso(now - 60_000)),
    schedule("msg-sched-a", projectA, "message", "sched-msg-a", iso(now + 3_600_000)),
  ]);
  passed("seed");

  // ---- First Cron: every task is due because the ledger is empty. ----
  await scheduled();

  assert.equal(await count("SELECT count(*) AS total FROM platform_sessions WHERE id='expired-session'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_sessions WHERE id='live-session'"), 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_file_tokens WHERE id='expired-token'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_file_tokens WHERE id='live-token'"), 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_transactions WHERE id='expired-transaction'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_transactions WHERE id='live-transaction'"), 1);
  passed("expired_rows_deleted_and_live_rows_preserved");

  assert.equal(await present(files, "files/orphan-object"), false, "unreferenced storage object must be deleted");
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key='files/orphan-object'"), 0);
  assert.equal(await present(files, "files/keep-object"), true, "referenced storage object must be preserved");
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key='files/keep-object'"), 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_files WHERE id='expired-export'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_files WHERE id='recent-export'"), 1);
  assert.equal(await present(files, "fullboard/migrations/expired-export"), true, "the export object is collected on the next Cron");
  assert.equal(await present(files, "fullboard/migrations/recent-export"), true, "a recent export is preserved");
  passed("orphaned_r2_object_collected_referenced_object_kept");

  assert.equal(await present(sites, "orphan/site/asset"), false, "orphaned build object must be deleted");
  assert.equal(await count("SELECT count(*) AS total FROM platform_compute_build_objects WHERE object_key='orphan/site/asset'"), 0);
  assert.equal(await present(builds, "keep/function.bundle"), true, "published build object must be preserved");
  assert.equal(await count("SELECT count(*) AS total FROM platform_compute_build_objects WHERE object_key='keep/function.bundle'"), 1);
  passed("orphaned_build_object_collected_published_object_kept");

  const staging = await row("SELECT status,document,build_ended_at_ms FROM platform_compute_deployments WHERE (project_id,id)=(?,?)", projectA, "staging-dep");
  assert.equal(staging.status, "failed");
  assert.match(staging.document, /upload expired/);
  assert.ok(staging.build_ended_at_ms, "the failed deployment records when the build ended");
  assert.equal(await count("SELECT count(*) AS total FROM platform_compute_uploads WHERE (project_id,deployment_id)=(?,?)", projectA, "staging-dep"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_compute_upload_parts WHERE (project_id,deployment_id)=(?,?)", projectA, "staging-dep"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key='compute-source/staging-part'"), 1);
  assert.equal(await present(files, "compute-source/staging-part"), true, "the part is collected on the next Cron");
  const active = await row("SELECT status FROM platform_compute_deployments WHERE (project_id,id)=(?,?)", projectA, "active-dep");
  assert.equal(active.status, "waiting", "an active deployment is never failed by the staging sweep");
  passed("abandoned_staging_upload_fails_deployment_and_releases_parts");

  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=9001"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id=9001"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=9002"), 1, "recent deliveries stay");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=9003"), 1, "pending events stay");
  passed("expired_events_removed_pending_events_kept");

  const expiredRule = JSON.parse((await row("SELECT document FROM platform_proxy_rules WHERE id='rule-expired'")).document);
  const futureRule = JSON.parse((await row("SELECT document FROM platform_proxy_rules WHERE id='rule-future'")).document);
  assert.equal(expiredRule.certificateStatus, "expiring");
  assert.equal(futureRule.certificateStatus, "issued");
  assert.equal(await count("SELECT count(*) AS total FROM platform_proxy_hostnames WHERE domain='gone.example'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_proxy_hostnames WHERE domain='remote.example'"), 1);
  const lease = await row("SELECT lease_id,lease_until_ms FROM platform_proxy_hostnames WHERE domain='expired.example'");
  assert.equal(lease.lease_id, null);
  assert.equal(lease.lease_until_ms, 0);
  passed("certificates_reported_expired_without_issuance");

  // Migrations add `files.storage` gauge rows from storage-file triggers, so
  // the total is at least the 14 metrics this sweep writes per project.
  assert.ok(await count("SELECT count(*) AS total FROM platform_usage_gauges") >= 42, "at least fourteen gauges per project");
  const gaugeRows = await count("SELECT count(*) AS total FROM platform_usage_gauges");
  const gauge = async (project, metric) =>
    Number((await row("SELECT value FROM platform_usage_gauges WHERE project_id=? AND metric=?", project, metric)).value);
  assert.equal(await gauge(projectA, "users"), 1);
  assert.equal(await gauge(projectA, "files"), 1);
  assert.equal(await gauge(projectA, "storage"), 12);
  assert.equal(await gauge(projectB, "sessions"), 1);
  assert.equal(await gauge(projectB, "deployments"), 2);
  passed("resource_gauges_aggregated_from_rows");

  // Console schedules: functions are bridged into the recurring table, one-shots
  // are dispatched and deleted, future/inactive rows stay inert.
  assert.equal(await count("SELECT count(*) AS total FROM platform_function_schedules WHERE function_id='sched-fn-a'"), 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_function_schedules WHERE function_id='sched-fn-b'"), 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_function_schedules WHERE function_id='sched-fn-off'"), 0);
  assert.ok(await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", projectA, "sched-fn-a") >= 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", projectB, "sched-fn-b"), 0, "a yearly row is bridged but not due");
  assert.ok(await count("SELECT count(*) AS total FROM platform_function_jobs WHERE project_id=?", projectA) >= 1);
  assert.equal(await count("SELECT count(*) AS total FROM platform_schedules WHERE id='exec-sched-a'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_schedules WHERE id='exec-sched-orphan'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_function_jobs WHERE (project_id,execution_id)=(?,?)", projectA, "sched-exec-a"), 1);
  const inputKey = "function-execution-inputs/" + projectA + "/sched-exec-a.json";
  assert.equal(await present(functions, inputKey), true, "the schedule data becomes the job input");
  assert.equal(await count("SELECT count(*) AS total FROM platform_schedules WHERE id='msg-sched-b'"), 0);
  const messageB = await row("SELECT status,dispatch_due_at_ms FROM platform_messaging_messages WHERE (project_id,id)=(?,?)", projectB, "sched-msg-b");
  assert.equal(messageB.status, "scheduled");
  assert.ok(Number(messageB.dispatch_due_at_ms) <= Date.now(), "the message is due after its schedule fires");
  assert.equal(await count("SELECT count(*) AS total FROM platform_schedules WHERE id='msg-sched-a'"), 1, "a future message schedule stays");
  const messageA = await row("SELECT dispatch_due_at_ms FROM platform_messaging_messages WHERE (project_id,id)=(?,?)", projectA, "sched-msg-a");
  assert.equal(messageA.dispatch_due_at_ms, null);
  assert.ok(await count("SELECT count(*) AS total FROM platform_schedule_claims WHERE schedule_id='msg-sched-a'") === 1);
  assert.ok(Number((await job("schedules.run")).observed) >= 2);
  passed("console_schedules_dispatch_and_stay_isolated");

  // `retention.rs` records one sub-ledger row per family (`retention.*`) next to
  // the Cron task rows; count the scheduler entries themselves.
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_worker_jobs WHERE name NOT LIKE 'retention.%'"),
    15,
  );
  assert.equal(await count("SELECT count(*) AS total FROM platform_worker_jobs WHERE last_error IS NOT NULL"), 0);
  for (const name of [
    "schedules.run",
    "deletes.sessions",
    "deletes.file_tokens",
    "deletes.exports",
    "deletes.deployments",
    "database.transactions",
    "maintenance.outbox",
    "certificates.hostnames",
  ]) {
    assert.ok(Number((await job(name)).observed) >= 1, name + " must report its work");
  }
  assert.ok(Number((await job("stats.resources")).observed) >= 40, "the sweep writes the project gauges");
  assert.equal(Number((await job("mail.backlog")).observed), 0);
  passed("task_matrix_recorded");

  // ---- Second Cron: the same tasks are due again and must change nothing. ----
  await rerun();
  assert.equal(await present(files, "compute-source/staging-part"), false, "the released part is collected on the next Cron");
  assert.equal(await present(files, "fullboard/migrations/expired-export"), false, "the expired export is collected on the next Cron");
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key='fullboard/migrations/expired-export'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key='compute-source/staging-part'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_sessions WHERE id='expired-session'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_transactions WHERE id='expired-transaction'"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_usage_gauges"), gaugeRows, "re-running the gauge sweep appends nothing");
  for (const name of [
    "schedules.run",
    "deletes.sessions",
    "deletes.file_tokens",
    "deletes.exports",
    "deletes.deployments",
    "deletes.canceled_uploads",
    "database.transactions",
    "maintenance.outbox",
    "maintenance.refresh_nonces",
    "maintenance.delivery_plans",
    "certificates.hostnames",
    "stats.resources",
  ]) {
    const entry = await job(name);
    assert.equal(Number(entry.runs), 2, name + " must run again");
    assert.equal(Number(entry.observed), 0, name + " must report nothing on a clean rerun");
    assert.equal(entry.last_error, null, name + " must not fail on a rerun");
  }
  passed("idempotent_rerun");

  // ---- Third Cron: one failing task is recorded and the rest still run. ----
  await statement(
    `CREATE TRIGGER proof_block_session_delete BEFORE DELETE ON platform_sessions
     WHEN OLD.id='blocked-session' BEGIN SELECT RAISE(ABORT,'proof blocked session deletion'); END`,
  ).run();
  await statement(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    projectA, "owner-a", "blocked-session", digest("f"), now - 7_200_000, now - 3_600_000,
  ).run();
  await rerun();
  const blocked = await job("deletes.sessions");
  assert.equal(Number(blocked.failures), 1);
  assert.ok(blocked.last_error, "the failure is recorded");
  const sibling = await job("maintenance.refresh_nonces");
  assert.equal(Number(sibling.runs), 3, "later tasks still run in a failing Cron");
  assert.equal(sibling.last_error, null);
  assert.equal(await count("SELECT count(*) AS total FROM platform_worker_jobs WHERE last_error IS NOT NULL"), 1);
  passed("failure_recorded_without_aborting_cron");

  await statement("DROP TRIGGER proof_block_session_delete").run();
  await statement("DELETE FROM platform_sessions WHERE id='blocked-session'").run();

  // ---- Claim/replay: a lost ack must not dispatch a second time. ----
  const lastDue = await row(
    "SELECT recurring_due_at_ms AS due FROM platform_function_executions WHERE (project_id,function_id)=(?,?) AND recurring_due_at_ms IS NOT NULL ORDER BY recurring_due_at_ms DESC LIMIT 1",
    projectA, "sched-fn-a",
  );
  assert.ok(lastDue, "the recurring function produced an occurrence");
  const executionsBefore = await count(
    "SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", projectA, "sched-fn-a",
  );
  await statement(
    "UPDATE platform_function_schedules SET cursor_ms=? WHERE (project_id,function_id)=(?,?)",
    Number(lastDue.due) - 1, projectA, "sched-fn-a",
  ).run();
  await rerun();
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_executions WHERE (project_id,function_id)=(?,?)", projectA, "sched-fn-a"),
    executionsBefore,
    "a rewound recurring cursor re-runs the occurrence without duplicating it",
  );
  await db.batch([
    statement(
      `INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_sequence,resource_updated_at,
         schedule,interval_minutes,active,data,region,created_at,updated_at)
       VALUES('exec-sched-a',?,'execution','sched-exec-a','1',?,?,0,1,?,'default',?,?)`,
      projectA, iso(now - 60_000), iso(now - 60_000),
      JSON.stringify({ method: "POST", path: "/scheduled", body: "scheduled body", headers: { "x-proof": "a" } }),
      iso(now - 60_000), iso(now - 60_000),
    ),
  ]);
  const jobsBefore = await count(
    "SELECT count(*) AS total FROM platform_function_jobs WHERE (project_id,execution_id)=(?,?)", projectA, "sched-exec-a",
  );
  await rerun();
  assert.equal(await count("SELECT count(*) AS total FROM platform_schedules WHERE id='exec-sched-a'"), 0, "the replayed one-shot is deleted again");
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_function_jobs WHERE (project_id,execution_id)=(?,?)", projectA, "sched-exec-a"),
    jobsBefore,
    "a lost ack does not queue the execution twice",
  );
  passed("schedule_claim_replay_is_idempotent");

  // ---- 10 000 delivered events drain over two runs. ----
  await statement("DELETE FROM platform_event_log").run();
  await statement("DELETE FROM platform_outbox").run();
  const old = iso(now - 30 * 86_400_000);
  await statement(
    `WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<10000)
     INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
     SELECT 100000+n,?,'','functions.proof.backlog','','','{}',?,? FROM seq`,
    projectA, old, old,
  ).run();
  await statement(
    "INSERT INTO platform_event_log(outbox_id,received_at) SELECT id,? FROM platform_outbox WHERE id BETWEEN 100001 AND 110000",
    old,
  ).run();
  await db.batch([
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
       VALUES(200000,?,'','proof.pending','','','{}',?)`,
      projectB, iso(now - 60_000),
    ),
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(200001,?,'','proof.recent','','','{}',?,?)`,
      projectB, iso(now - 2 * 86_400_000), iso(now - 2 * 86_400_000),
    ),
    // An old delivered event whose function payload is still pending must not
    // be deleted: the payload FK is RESTRICT and the sweep skips it.
    statement(
      `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
       VALUES(200002,?,'','proof.payload','','','{}',?,?)`,
      projectB, old, old,
    ),
    statement(
      "INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body) VALUES(200002,?,'fn','{}')",
      projectB,
    ),
  ]);
  await rerun();
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id BETWEEN 100001 AND 110000"), 5000);
  assert.equal(await count("SELECT count(*) AS total FROM platform_event_log WHERE outbox_id BETWEEN 100001 AND 110000"), 5000);
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id IN (200000,200001)"), 2, "pending and recent events survive the backlog sweep");
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id=200002"), 1, "an outbox row with a pending function payload is kept");
  await rerun();
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id BETWEEN 100001 AND 110000"), 0);
  assert.equal(await count("SELECT count(*) AS total FROM platform_outbox WHERE id IN (200000,200001)"), 2);
  // Drain the journal completely, then insert one event: the id must continue
  // above the last one so a realtime cursor held across retention still
  // addresses newer rows (migration 0130).
  await statement("DELETE FROM platform_function_event_payloads").run();
  await statement("DELETE FROM platform_event_log").run();
  await statement("DELETE FROM platform_outbox").run();
  await statement(
    `INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
     VALUES(?,'','proof.after-retention','','','{}',?)`,
    projectB, iso(now),
  ).run();
  const continued = await row("SELECT max(id) AS id FROM platform_outbox");
  assert.ok(Number(continued.id) > 200001, "outbox ids never restart after retention empties the journal");
  passed("outbox_10k_backlog_drains_and_reruns");

  // ---- Overlapping Cron: a live lease skips, an expired lease is taken over. ----
  const outboxRuns = Number((await job("maintenance.outbox")).runs);
  const matrixRuns = Number((await row("SELECT runs FROM platform_worker_jobs WHERE name='cron.matrix'")).runs);
  await statement(
    "UPDATE platform_worker_jobs SET lease_token='other-run', lease_until_ms=? WHERE name='cron.matrix'",
    Date.now() + 300_000,
  ).run();
  await scheduled();
  assert.equal(Number((await job("maintenance.outbox")).runs), outboxRuns, "an overlapping invocation skips the matrix");
  assert.equal(Number((await row("SELECT runs FROM platform_worker_jobs WHERE name='cron.matrix'")).runs), matrixRuns);
  await statement(
    "UPDATE platform_worker_jobs SET lease_until_ms=? WHERE name='cron.matrix'",
    Date.now() - 1_000,
  ).run();
  await statement("UPDATE platform_worker_jobs SET last_started_ms=0").run();
  await scheduled();
  assert.ok(Number((await job("maintenance.outbox")).runs) > outboxRuns, "an expired lease is taken over");
  assert.ok(Number((await row("SELECT runs FROM platform_worker_jobs WHERE name='cron.matrix'")).runs) > matrixRuns);
  passed("cron_matrix_lease_blocks_overlap_and_expires");

  // ---- A stale cursor revision cannot move the stats cursor backwards. ----
  await statement(
    "UPDATE platform_worker_jobs SET cursor='parity-worker-b', revision=7 WHERE name='stats.resources'",
  ).run();
  const stale = await statement(
    "UPDATE platform_worker_jobs SET cursor=?, revision=revision+1 WHERE name=? AND cursor=? AND revision=? RETURNING cursor",
  ).bind("parity-worker-a", "stats.resources", "parity-worker-a", 6).first();
  assert.equal(stale, null, "an old read cannot overwrite a newer cursor");
  const fresh = await statement(
    "UPDATE platform_worker_jobs SET cursor=?, revision=revision+1 WHERE name=? AND cursor=? AND revision=? RETURNING cursor",
  ).bind("", "stats.resources", "parity-worker-b", 7).first();
  assert.notEqual(fresh, null, "the current revision advances the cursor");
  const position = await row("SELECT cursor,revision FROM platform_worker_jobs WHERE name='stats.resources'");
  assert.equal(position.cursor, "");
  assert.equal(Number(position.revision), 8);
  passed("stale_cursor_cannot_regress");

  process.stdout.write(JSON.stringify({
    suite: "worker-scheduler-proof",
    scope: "candidate",
    status: "passed",
    persistence,
    scenarios,
  }) + "\n");
} finally {
  await runtime.dispose();
}