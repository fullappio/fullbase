// Jobs-event inbox proof.
//
// The jobs service signs a CloudEvent per build callback and retries any
// non-2xx, so `POST /v1/jobs/event` has to verify the HMAC, store the event
// once, apply it to the deployment or execution it names, and acknowledge
// without re-applying a redelivery. This proof seeds two projects and drives
// the real Worker through:
//
//   - a valid start/log/artifact/exit/complete sequence that ends `ready`
//   - an execution response that fills status, response, headers and logs
//   - a duplicate delivery that leaves one inbox row and one log line
//   - an unsigned and a wrongly signed event (401)
//   - an unknown type (204, stored `ignored` / `unknown_type`)
//   - an event claiming another project, and one naming another project's
//     deployment (403, nothing stored)
//   - a bounded replay (16 of 18 pending events) and a bounded prune
//     (32 of 34 expired terminal events)
//
// Usage, from the repository root (the Worker bundle must be built):
//
//   node crates/fullboard/migration/fixtures/jobs-events-proof.mjs \
//     crates/fullboard/worker /tmp/fullboard-jobs-state

import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { storeModules } from "./worker-harness.mjs";

const [workerDirectory, dataDirectory] = process.argv.slice(2);
if (!workerDirectory || !dataDirectory) {
  throw new Error(
    "Usage: node jobs-events-proof.mjs <worker directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const projectA = "jobs-proof-a";
const projectB = "jobs-proof-b";
const key = "standard_synthetic_jobs_proof";
const secret = "synthetic-jobs-secret";
const stamp = "2026-01-01T00:00:00.000+00:00";
const replayLimit = 16;
const pruneLimit = 32;
const retentionMs = 7 * 24 * 60 * 60 * 1000;
const scenarios = [];
const passed = (id) => scenarios.push({ id: "jobs-events-proof:" + id, status: "passed" });

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(workerDirectory, "entry.mjs") },
      ...storeModules(workerDirectory),
      { type: "ESModule", path: resolve(workerDirectory, "build/worker/shim.mjs") },
      { type: "ESModule", path: resolve(workerDirectory, "build/index.js") },
      { type: "CompiledWasm", path: resolve(workerDirectory, "build/index_bg.wasm") },
    ],
    modulesRoot: workerDirectory,
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "jobs-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    workerLoaders: { COMPUTE_LOADER: {} },
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-jobs-proof-key",
      _APP_DOMAIN: "127.0.0.1",
      _APP_DOMAIN_SITES: "jobs.example.com",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_JOBS_SECRET: secret,
      _APP_COMPUTE_BUILD_TIMEOUT: "900",
    },
  }),
);

// D1's exec() runs one newline-separated query per line, so replay migrations through
// prepare(). Depth and CASE tracking keep trigger bodies and their inner semicolons intact.
function sqlStatements(sql) {
  const statements = [];
  let current = "";
  let depth = 0;
  let cases = 0;
  let quote = null;
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote) {
      current += character;
      if (character === quote) {
        if (sql[index + 1] === quote) {
          current += sql[index + 1];
          index += 1;
        } else {
          quote = null;
        }
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      current += character;
      continue;
    }
    if (sql.startsWith("--", index)) {
      const end = sql.indexOf("\n", index);
      index = end < 0 ? sql.length : end;
      continue;
    }
    if (/[A-Za-z_]/.test(character)) {
      let end = index;
      while (end < sql.length && /[A-Za-z0-9_]/.test(sql[end])) end += 1;
      const word = sql.slice(index, end).toUpperCase();
      current += sql.slice(index, end);
      index = end - 1;
      if (word === "BEGIN") depth += 1;
      else if (word === "CASE") cases += 1;
      else if (word === "END") cases > 0 ? (cases -= 1) : (depth -= 1);
      continue;
    }
    current += character;
    if (character === ";" && depth <= 0) {
      if (current.trim()) statements.push(current.trim());
      current = "";
    }
  }
  if (current.trim()) statements.push(current.trim());
  return statements;
}

let db;

async function seedSchema() {
  const present = await db
    .prepare("SELECT count(*) AS total FROM sqlite_master WHERE type='table' AND name='platform_projects'")
    .first();
  if (present.total !== 0) return;
  const directory = resolve(workerDirectory, "migrations");
  for (const file of readdirSync(directory).sort()) {
    for (const statement of sqlStatements(readFileSync(resolve(directory, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
}

async function seedProject(project) {
  await db
    .prepare("INSERT INTO platform_projects(id,services) VALUES(?,?)")
    .bind(project, '{"functions":true,"sites":true,"proxy":true}')
    .run();
}

async function seedResource(project, kind, id, sequence) {
  const model = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    runtime: "node-22",
    version: "v2",
    entrypoint: "index.js",
    commands: "",
    installCommand: "",
    buildCommand: "",
    outputDirectory: "",
    adapter: "",
    fallbackFile: "",
    scopes: ["users.read"],
    logging: false,
    live: true,
  };
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document) VALUES(?,?,?,?,'',1,30,?,?)",
    )
    .bind(project, kind, id, sequence, JSON.stringify(["any"]), JSON.stringify(model))
    .run();
}

async function seedDeployment(project, kind, resource, resourceSequence, id, sequence, { active } = {}) {
  const model = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    resourceId: resource,
    resourceType: kind + "s",
    status: "waiting",
    type: "manual",
    entrypoint: "index.js",
    buildLogs: "",
    buildDuration: null,
    buildStartedAt: null,
    buildEndedAt: null,
    buildSize: 0,
    sourceSize: 0,
    totalSize: 0,
    activate: active === true,
  };
  await db
    .prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document,adapter,fallback_file) VALUES(?,?,?,?,?,?,?,'waiting',?,'','')",
    )
    .bind(
      project,
      id,
      kind,
      resource,
      resourceSequence,
      sequence,
      Date.parse(stamp),
      JSON.stringify(model),
    )
    .run();
}

async function seedExecution(project, functionId, sequence, id) {
  const response = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    resourceId: functionId,
    resourceType: "functions",
    deploymentId: "dep-a",
    trigger: "http",
    status: "processing",
    requestMethod: "POST",
    requestPath: "/",
    requestHeaders: [],
    responseStatusCode: 0,
    responseHeaders: [],
    responseBody: "",
    logs: "",
    errors: "",
    duration: 0,
  };
  await db
    .prepare(
      "INSERT INTO platform_function_executions(sequence,project_id,function_id,function_sequence,id,created_at_ms,source_order,response) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(sequence, project, functionId, "1", id, Date.parse(stamp), sequence, JSON.stringify(response))
    .run();
}

function envelope(id, type, data) {
  return {
    specversion: "1.0",
    id,
    type,
    source: "jobs-service",
    subject: "build",
    time: new Date().toISOString(),
    datacontenttype: "application/json",
    data,
  };
}

function signature(body) {
  return "sha256=" + createHmac("sha256", secret).update(body).digest("hex");
}

async function post(body, { project = projectA, signed = true, signatureValue } = {}) {
  const headers = { "content-type": "application/json" };
  if (signed) headers["x-signature-256"] = signatureValue ?? signature(body);
  const url = `http://127.0.0.1/v1/jobs/event?project=${encodeURIComponent(project)}`;
  const response = await runtime.dispatchFetch(url, { method: "POST", headers, body });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

async function send(event, options) {
  return post(JSON.stringify(event), options);
}

function jobMeta(project, deployment) {
  return { projectId: project, deploymentId: deployment, resourceId: "fn-a", resourceType: "functions" };
}

async function inbox(id, project = projectA) {
  return db
    .prepare("SELECT status,reason,target_kind,target_id,attempts FROM platform_jobs_events WHERE project_id=? AND id=?")
    .bind(project, id)
    .first();
}

async function deployment(id, project = projectA) {
  const row = await db
    .prepare("SELECT status,document,adapter FROM platform_compute_deployments WHERE project_id=? AND id=?")
    .bind(project, id)
    .first();
  return { ...row, model: JSON.parse(row.document) };
}

async function count(sql, ...bindings) {
  return (await db.prepare(sql).bind(...bindings).first()).total;
}

try {
  db = await runtime.getD1Database("PLATFORM");
  await seedSchema();
  await seedProject(projectA);
  await seedProject(projectB);
  await seedResource(projectA, "function", "fn-a", "1");
  await seedResource(projectB, "function", "fn-b", "2");
  await seedDeployment(projectA, "function", "fn-a", "1", "dep-a", "1");
  await seedDeployment(projectB, "function", "fn-b", "2", "dep-b", "2");
  await seedExecution(projectA, "fn-a", 1, "exec-a");
  await seedExecution(projectA, "fn-a", 2, "exec-b");

  // --- A valid sequence applies to the deployment --------------------------------------
  const start = envelope("start-1", "orchestrator.job.start", {
    jobId: "job-a",
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(start)).status, 204);
  let row = await deployment("dep-a");
  assert.equal(row.status, "building");
  assert.ok(row.model.buildStartedAt, "the first callback starts the build clock");
  let stored = await inbox("start-1");
  assert.deepEqual(stored, {
    status: "applied",
    reason: "",
    target_kind: "deployment",
    target_id: "dep-a",
    attempts: 1,
  });

  const log = envelope("log-1", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["step one", "step two"],
    stream: "stdout",
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(log)).status, 204);
  row = await deployment("dep-a");
  assert.match(row.model.buildLogs, /step one\nstep two\n/);

  // A redelivery is acknowledged but not applied twice.
  assert.equal((await send(log)).status, 204);
  row = await deployment("dep-a");
  assert.equal(row.model.buildLogs.split("step one").length - 1, 1, "the duplicate log is not appended twice");
  assert.equal(await count("SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id=?", projectA, "log-1"), 1);
  stored = await inbox("log-1");
  assert.equal(stored.attempts, 1, "the duplicate does not consume an attempt");
  assert.equal((await send(log)).status, 204);
  passed("duplicate_is_idempotent");

  const source = envelope("artifact-source", "orchestrator.job.artifact", {
    jobId: "job-a",
    artifactId: "sourceSize",
    artifactType: "stat",
    status: "success",
    content: 1234,
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(source)).status, 204);
  assert.equal((await deployment("dep-a")).model.sourceSize, 1234);

  const output = envelope("artifact-output", "orchestrator.job.artifact", {
    jobId: "job-a",
    artifactId: "output",
    artifactType: "upload",
    status: "success",
    content: 2048,
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(output)).status, 204);
  row = await deployment("dep-a");
  assert.equal(row.model.buildSize, 2048);
  assert.equal(row.model.totalSize, 3282);
  assert.equal(row.status, "building", "an output alone does not finish the join");

  const timed = envelope("exit-1", "orchestrator.job.exit", {
    jobId: "job-a",
    exitCode: 0,
    reason: null,
    image: "node:22",
    durationSeconds: 12,
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(timed)).status, 204);
  assert.equal((await deployment("dep-a")).model.buildDuration, 12);

  const done = envelope("complete-1", "orchestrator.job.complete", {
    jobId: "job-a",
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(done)).status, 204);
  row = await deployment("dep-a");
  assert.equal(row.status, "ready");
  assert.match(row.model.buildLogs, /Deployment finished\./);
  assert.equal(row.model.totalSize, 3282);
  const updates = await count(
    "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND event=? AND audit_event='deployment.update'",
    projectA,
    "functions.fn-a.deployments.dep-a.update",
  );
  assert.ok(updates >= 1, "the outcome is announced like a native build");
  assert.equal((await inbox("complete-1")).status, "applied");
  passed("valid_sequence_applies");

  // --- A failed artifact and a canceled build stay sealed ------------------------------
  await seedDeployment(projectA, "function", "fn-a", "1", "dep-fail", "2");
  const failed = envelope("artifact-fail", "orchestrator.job.artifact", {
    jobId: "job-fail",
    artifactId: "output",
    artifactType: "upload",
    status: "failed",
    error: { code: "archive_corrupt", message: "raw detail must not leak" },
    meta: jobMeta(projectA, "dep-fail"),
  });
  assert.equal((await send(failed)).status, 204);
  row = await deployment("dep-fail");
  assert.equal(row.status, "failed");
  assert.match(row.model.buildLogs, /The source archive is corrupt or incomplete\./);
  assert.doesNotMatch(row.model.buildLogs, /raw detail must not leak/);
  assert.equal((await inbox("artifact-fail")).status, "applied");
  passed("failed_artifact_seals_outcome");

  // --- An execution response fills status, response, headers and logs -------------------
  const response = envelope("response-1", "orchestrator.deployment.response", {
    deploymentId: "dep-a",
    invocationId: "exec-a",
    requestMethod: "POST",
    requestPath: "/",
    requestPathTruncated: false,
    requestHeaders: null,
    requestHeadersTruncated: false,
    durationSeconds: 1.5,
    statusCode: 201,
    body: "{\"ok\":true}",
    bodyEncoding: null,
    bodyTruncated: false,
    error: null,
    logs: "execution log line",
    meta: { projectId: projectA },
  });
  assert.equal((await send(response)).status, 204);
  let execution = await db
    .prepare("SELECT response FROM platform_function_executions WHERE project_id=? AND id=?")
    .bind(projectA, "exec-a")
    .first();
  let executed = JSON.parse(execution.response);
  assert.equal(executed.status, "completed");
  assert.equal(executed.responseStatusCode, 201);
  assert.equal(executed.responseBody, "{\"ok\":true}");
  assert.equal(executed.logs, "execution log line");
  assert.equal(executed.errors, "");
  assert.equal(executed.duration, 1.5);
  assert.equal((await send(response)).status, 204);
  assert.equal((await inbox("response-1")).status, "applied");
  const finished = await db
    .prepare("SELECT response FROM platform_function_executions WHERE project_id=? AND id=?")
    .bind(projectA, "exec-a")
    .first();
  assert.equal(JSON.parse(finished.response).logs, "execution log line", "a terminal execution is sealed");

  const bad = envelope("response-2", "orchestrator.deployment.response", {
    deploymentId: "dep-a",
    invocationId: "exec-b",
    requestMethod: "GET",
    requestPath: "/",
    requestPathTruncated: false,
    requestHeaders: null,
    requestHeadersTruncated: false,
    durationSeconds: null,
    statusCode: null,
    body: null,
    bodyEncoding: null,
    bodyTruncated: false,
    error: { code: "deployment_forward_failed", message: "no replica" },
    meta: { projectId: projectA },
  });
  assert.equal((await send(bad)).status, 204);
  execution = await db
    .prepare("SELECT response FROM platform_function_executions WHERE project_id=? AND id=?")
    .bind(projectA, "exec-b")
    .first();
  executed = JSON.parse(execution.response);
  assert.equal(executed.status, "failed");
  assert.equal(executed.errors, "no replica");
  passed("execution_response_applies");

  // --- Authentication fails closed ------------------------------------------------------
  const bare = envelope("forged-unsigned", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["forged"],
    meta: jobMeta(projectA, "dep-a"),
  });
  let refused = await send(bare, { signed: false });
  assert.equal(refused.status, 401);
  assert.equal(refused.body.type, "user_unauthorized");
  const wrong = await send(bare, { signatureValue: signature("another body") });
  assert.equal(wrong.status, 401);
  assert.equal((await inbox("forged-unsigned")), null, "a rejected event is not stored");
  passed("invalid_signature_is_rejected");

  // --- Unknown types are acknowledged and recorded --------------------------------------
  const unknown = envelope("unknown-1", "orchestrator.event.future", {
    anything: { nested: true },
    meta: { projectId: projectA },
  });
  assert.equal((await send(unknown)).status, 204);
  assert.deepEqual(await inbox("unknown-1"), {
    status: "ignored",
    reason: "unknown_type",
    target_kind: "unknown",
    target_id: "",
    attempts: 1,
  });
  passed("unknown_type_is_ignored");

  // --- Another project's event is rejected ----------------------------------------------
  const foreignProject = envelope("foreign-1", "orchestrator.job.log", {
    jobId: "job-b",
    lines: ["foreign"],
    meta: jobMeta(projectB, "dep-b"),
  });
  refused = await send(foreignProject, { project: projectA });
  assert.equal(refused.status, 403);
  assert.equal(refused.body.type, "general_access_forbidden");
  assert.equal(await inbox("foreign-1"), null, "a foreign project event is not stored");

  const foreignTarget = envelope("foreign-2", "orchestrator.job.log", {
    jobId: "job-b",
    lines: ["foreign"],
    meta: jobMeta(projectA, "dep-b"),
  });
  refused = await send(foreignTarget, { project: projectA });
  assert.equal(refused.status, 403, "a deployment of another project is rejected");
  assert.equal(await inbox("foreign-2"), null);
  assert.equal((await deployment("dep-b", projectB)).status, "waiting", "the other project is untouched");
  passed("foreign_project_is_rejected");

  // --- Replay is bounded ----------------------------------------------------------------
  const now = Date.now();
  for (let index = 1; index <= replayLimit + 2; index += 1) {
    const id = "dep-r" + index;
    await seedDeployment(projectA, "function", "fn-a", "1", id, String(index + 10));
    const payload = JSON.stringify(
      envelope("replay-" + index, "orchestrator.job.start", {
        jobId: "job-r" + index,
        meta: jobMeta(projectA, id),
      }),
    );
    await db
      .prepare(
        "INSERT INTO platform_jobs_events(project_id,id,type,target_kind,target_id,status,payload,received_at_ms) VALUES(?,?,?,?,?,'pending',?,?)",
      )
      .bind(projectA, "replay-" + index, "orchestrator.job.start", "deployment", id, payload, now - 10_000 + index)
      .run();
  }
  const trigger = envelope("trigger-1", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["late line"],
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(trigger)).status, 204);
  let appliedReplay = await count(
    "SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id LIKE 'replay-%' AND status='applied'",
    projectA,
  );
  let pendingReplay = await count(
    "SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id LIKE 'replay-%' AND status='pending'",
    projectA,
  );
  assert.equal(appliedReplay, replayLimit);
  assert.equal(pendingReplay, 2);
  assert.equal((await deployment("dep-r1")).status, "building");

  const trigger2 = envelope("trigger-2", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["late line two"],
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(trigger2)).status, 204);
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id LIKE 'replay-%' AND status='pending'", projectA),
    0,
  );
  passed("replay_is_bounded");

  // --- Prune is bounded -----------------------------------------------------------------
  for (let index = 1; index <= pruneLimit + 2; index += 1) {
    await db
      .prepare(
        "INSERT INTO platform_jobs_events(project_id,id,type,target_kind,target_id,status,payload,received_at_ms,applied_at_ms) VALUES(?,?,?,?,'',?,?,?,?)",
      )
      .bind(
        projectA,
        "prune-" + index,
        "orchestrator.event.future",
        "unknown",
        "applied",
        "{}",
        now - retentionMs - 60_000,
        now - retentionMs - 60_000,
      )
      .run();
  }
  const trigger3 = envelope("trigger-3", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["late line three"],
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(trigger3)).status, 204);
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id LIKE 'prune-%'", projectA),
    pruneLimit + 2 - pruneLimit,
  );
  assert.ok((await inbox("log-1")) !== null, "a fresh terminal event survives the sweep");

  const trigger4 = envelope("trigger-4", "orchestrator.job.log", {
    jobId: "job-a",
    lines: ["late line four"],
    meta: jobMeta(projectA, "dep-a"),
  });
  assert.equal((await send(trigger4)).status, 204);
  assert.equal(
    await count("SELECT count(*) AS total FROM platform_jobs_events WHERE project_id=? AND id LIKE 'prune-%'", projectA),
    0,
  );
  passed("prune_is_bounded");

  process.stdout.write(
    JSON.stringify({
      suite: "jobs-events-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}