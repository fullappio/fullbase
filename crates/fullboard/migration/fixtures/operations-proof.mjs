// Local operations proof.
//
// Creates the fixture schema in a throwaway local Wrangler state, seeds the
// outbox, queue ledgers, expiry rows and usage series, then runs every new
// operational command through the Rust CLI. The schema fixture mirrors the
// operational columns instead of applying the migration files, which are edited
// concurrently on this branch. It checks:
//
// - queue counts over the webhook, VCS, function, messaging and outbox ledgers;
// - bounded, idempotent queue retry, its type filter and a non-mutating dry run;
// - bounded, idempotent maintenance (expiry, uploads, settled outbox) without
//   deleting a payload-referenced event;
// - retention dry-run/apply with per-table counts, family filtering and bounded
//   replay;
// - resource gauges, a bounded project-range rebuild and usage summaries;
// - usage verification, including orphan-project and invalid-row findings;
// - an R2 orphan report over the deletion ledgers;
// - vars/doctor output never contains a configured secret value, and
//   `doctor --json` stays a stable machine-readable object;
// - every command is safe and correctly reported on a database with no schema.
//
// Usage:
//   cargo +1.99.1 build -p fullboard-migration --offline
//   node crates/fullboard/migration/fixtures/operations-proof.mjs \
//     [target/debug/fullboard-migration] \
//     [crates/fullboard/worker/node_modules/.bin/wrangler] \
//     [crates/fullboard/worker/wrangler.toml]
//
// The proof runs `wrangler d1` locally and needs no network or Cloudflare login.
// Set KEEP_PROOF_STATE=1 to keep the temporary Wrangler state for debugging.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const fixtures = dirname(fileURLToPath(import.meta.url));
const root = resolve(fixtures, "../../../..");
const binary = resolve(process.argv[2] ?? join(root, "target/debug/fullboard-migration"));
const wrangler = resolve(process.argv[3] ?? join(root, "crates/fullboard/worker/node_modules/.bin/wrangler"));
const config = resolve(process.argv[4] ?? join(root, "crates/fullboard/worker/wrangler.toml"));
const database = "fullboard-platform-local";
const canary = "operations-proof-secret-canary-7d2f";
const placeholder = "your-secret-key";

const temporary = mkdtempSync(join(tmpdir(), "fullboard-operations-"));
const keep = process.env.KEEP_PROOF_STATE === "1";
if (keep) process.stderr.write("proof state: " + temporary + "\n");
const state = join(temporary, "state");
const emptyState = join(temporary, "empty-state");
const scenarios = [];
let sqlFile = 0;

const passed = (id) => scenarios.push({ id: "operations-proof:" + id, status: "passed" });

function processEnv(extra) {
  return {
    ...process.env,
    CI: "1",
    WRANGLER_SEND_METRICS: "false",
    NO_COLOR: "1",
    _APP_OPENSSL_KEY_V1: canary,
    _APP_OPENSSL_KEY_CURRENT: "1",
    ...extra,
  };
}

function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    encoding: "utf8",
    maxBuffer: 128 * 1024 * 1024,
    env: processEnv(options.env),
    cwd: root,
  });
  if (result.error) {
    throw result.error;
  }
  return { status: result.status, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

function assertClean(label, result) {
  assert.ok(!result.stdout.includes(canary), label + " stdout must not contain the secret value");
  assert.ok(!result.stderr.includes(canary), label + " stderr must not contain the secret value");
}

function wranglerSql(sql, persist = state) {
  const file = join(temporary, `sql-${++sqlFile}.sql`);
  writeFileSync(file, sql.endsWith("\n") ? sql : sql + "\n");
  const result = run(wrangler, [
    "d1",
    "execute",
    database,
    "--config",
    config,
    "--local",
    "--persist-to",
    persist,
    "--json",
    "--file",
    file,
  ]);
  assert.equal(result.status, 0, "wrangler d1 execute failed: " + result.stdout + result.stderr);
  const entries = JSON.parse(result.stdout);
  return entries.flatMap((entry) => entry.results ?? []);
}

function applySchema(persist) {
  const schema = readFileSync(join(fixtures, "operations-schema.sql"), "utf8");
  wranglerSql(schema, persist);
}

function operation(command, args = [], env = {}, persist = state) {
  const result = run(binary, [command, wrangler, config, persist, ...args], { env });
  assertClean(command, result);
  let payload = null;
  try {
    payload = JSON.parse(result.stdout.trim());
  } catch {
    throw new Error(`${command} did not print one JSON object.\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
  }
  return { ...result, payload };
}

function succeed(command, args = [], env = {}, persist = state) {
  const result = operation(command, args, env, persist);
  assert.equal(result.status, 0, `${command} failed: ${result.stderr}${result.stdout}`);
  return result.payload;
}

function queueCount(payload, name) {
  return payload.queues.find((queue) => queue.name === name)?.count;
}

const now = Date.now();
const old = now - 8 * 86_400_000;
const recent = now - 3_600_000;
const iso = (millis) => new Date(millis).toISOString();
const oldIso = iso(old);
const recentIso = iso(recent);

try {
  assert.ok(run(binary, ["--help"]).status !== 0, "the migrated CLI answers its usage without a mode");
  applySchema(state);

  // Seed one project plus the console project, queues, expiry rows and usage.
  wranglerSql(`
INSERT INTO platform_projects(id) VALUES('ops-proof');

INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile)
VALUES('ops-proof','ops-user',1,0,1,'{}','{"name":"Operations Proof"}');

INSERT INTO platform_teams(project_id,id,name,created_at,updated_at)
VALUES('ops-proof','ops-team','Ops Team','${recentIso}','${recentIso}');

INSERT INTO platform_database_catalog(project_id,id,type,response) VALUES('ops-proof','ops-db','legacy','{}');
INSERT INTO platform_collection_catalog(project_id,database_id,id,response)
VALUES('ops-proof','ops-db','ops-collection','{}');
INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response)
VALUES('ops-proof','ops-db','ops-collection','ops-record','{}');

INSERT INTO platform_storage_buckets(project_id,id,generation,response)
VALUES('ops-proof','ops-bucket','ops-generation','{}');

INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response)
VALUES
  ('ops-proof','ops-bucket','ops-generation','ready-file','ops-proof/ready','ready',0,'{"sizeActual":100}'),
  ('ops-proof','ops-bucket','ops-generation','expired-upload','ops-proof/expired','uploading',${now - 60_000},'{}'),
  ('ops-proof','ops-bucket','ops-generation','live-upload','ops-proof/live','uploading',${now + 3_600_000},'{}');

INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES
  ('ops-proof/gc-due',${now - 1}),
  ('ops-proof/ready',${now - 1});
INSERT INTO platform_storage_upload_gc(object_key,upload_id) VALUES('ops-proof/aborted','upload-1');

INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id)
VALUES('ops-proof','function','ops-function','1','ops-deployment');
INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status)
VALUES('ops-proof','ops-deployment','function','ops-function','1','1',${now},'failed');
INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,received,options,created_at_ms)
VALUES('ops-proof','ops-deployment',1000,2,1,'{}',${now});

INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data)
VALUES
  ('ops-proof','message-sent',1,'${recentIso}','${recentIso}','email','sent','{}'),
  ('ops-proof','message-failed',2,'${recentIso}','${recentIso}','email','failed','{}'),
  ('ops-proof','message-processing',3,'${recentIso}','${recentIso}','email','processing','{}');
INSERT INTO platform_messaging_topics(project_id,id,sequence,name,created_at,updated_at)
VALUES('ops-proof','ops-topic',1,'Ops','${recentIso}','${recentIso}');

INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors)
VALUES
  ('ops-proof','ops-user','expired-session-1','${"a".repeat(64)}',${now - 100_000},${now - 3_000},1),
  ('ops-proof','ops-user','expired-session-2','${"b".repeat(64)}',${now - 100_000},${now - 2_000},1),
  ('ops-proof','ops-user','expired-session-3','${"c".repeat(64)}',${now - 100_000},${now - 1_000},1),
  ('ops-proof','ops-user','live-session','${"d".repeat(64)}',${now - 1_000},${now + 3_600_000},1);

INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms)
VALUES('ops-proof','ops-user','live-session','expired-nonce',${now - 1_000});

INSERT INTO platform_file_tokens(project_id,id,bucket_id,file_id,object_key,resource_internal_id,issued_at,expires_at_ms,response)
VALUES
  ('ops-proof','expired-token-1','ops-bucket','ready-file',NULL,'ops-proof/ready',${now - 2_000},${now - 1_000},'{}'),
  ('ops-proof','expired-token-2','ops-bucket','ready-file',NULL,'ops-proof/ready',${now - 2_000},${now - 500},'{}'),
  ('ops-proof','live-token','ops-bucket','ready-file',NULL,'ops-proof/ready',${now - 2_000},${now + 3_600_000},'{}');

INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,expires_at_ms,response)
VALUES
  ('ops-proof','ops-user','expired-account-token','generic','${"1".repeat(64)}',${now - 1_000},'{}'),
  ('ops-proof','ops-user','live-account-token','generic','${"2".repeat(64)}',${now + 3_600_000},'{}');

INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms)
VALUES
  ('ops-proof','ops-user','expired-mfa','totp',${now - 2_000},${now - 1_000}),
  ('ops-proof','ops-user','live-mfa','totp',${now - 2_000},${now + 3_600_000});

INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)
VALUES
  ('ops-proof','expired-passkey-challenge','${"3".repeat(64)}','challenge-expired',${now - 1_000}),
  ('ops-proof','live-passkey-challenge','${"4".repeat(64)}','challenge-live',${now + 3_600_000});

INSERT INTO platform_passkey_tokens(project_id,user_id,id,proof_digest,expires_at_ms)
VALUES('ops-proof','ops-user','expired-passkey-token','${"5".repeat(64)}',${now - 1_000});

INSERT INTO platform_oauth2_flows(project_id,provider,nonce,state_digest,provider_revision,callback_uri,scopes,expires_at_ms)
VALUES
  ('ops-proof','github','expired-flow','state-1','1','https://ops.example.test/callback','[]',${now - 1_000}),
  ('ops-proof','github','live-flow','state-2','1','https://ops.example.test/callback','[]',${now + 3_600_000});

INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
VALUES
  (9001,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${oldIso}','${oldIso}'),
  (9002,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${oldIso}','${oldIso}'),
  (9003,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}','${recentIso}'),
  (9004,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL),
  (9005,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL),
  (9006,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL),
  (9007,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL),
  (9008,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL),
  (9009,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${recentIso}',NULL);

INSERT INTO platform_event_log(outbox_id,received_at) VALUES(9001,'${oldIso}'),(9002,'${oldIso}');
INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body)
VALUES(9002,'ops-proof','ops-function','{}');

INSERT INTO platform_webhooks(project_id,id,sequence,name,url,events,enabled,secret,created_at,created_at_ms,updated_at)
VALUES('ops-proof','ops-webhook',1,'Ops','https://ops.example.test/hook','["users.*"]',1,'','${recentIso}',${recent},'${recentIso}');

INSERT INTO platform_webhook_deliveries(id,project_id,webhook_id,outbox_id,event,payload,status,attempts,next_attempt_at_ms,created_at_ms)
VALUES
  (1,'ops-proof','ops-webhook',9005,'users.ops-user.update','{}','failed',10,${now},${recent}),
  (2,'ops-proof','ops-webhook',9006,'users.ops-user.update','{}','sending',1,${now + 120_000},${recent}),
  (3,'ops-proof','ops-webhook',9008,'users.ops-user.update','{}','failed',10,${now},${recent}),
  (4,'ops-proof','ops-webhook',9007,'users.ops-user.update','{}','delivered',1,${now},${old}),
  (5,'ops-proof','ops-webhook',9009,'users.ops-user.update','{}','skipped',0,${now},${old});

INSERT INTO platform_vcs_jobs(project_id,id,provider,kind,event,payload,status,attempts,available_at_ms,created_at,updated_at)
VALUES
  ('ops-proof','ops-vcs-failed','github','build','push','{}','failed',3,0,'${recentIso}','${recentIso}'),
  ('ops-proof','ops-vcs-processing','github','build','push','{}','processing',1,0,'${recentIso}','${recentIso}'),
  ('ops-proof','ops-vcs-done','github','build','push','{}','done',1,0,'${recentIso}','${recentIso}');

INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
VALUES
  ('ops-proof','ops-function','1','execution-failed',${now},1,'{"status":"failed"}'),
  ('ops-proof','ops-function','1','execution-completed',${now},2,'{"status":"completed"}');
INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms)
VALUES('ops-proof','execution-completed',${now + 3_600_000});
INSERT INTO platform_function_jobs(project_id,execution_id,due_at_ms,input_digest,actor_id,started_at_ms)
VALUES('ops-proof','execution-completed',${now},'${"6".repeat(64)}','',${now});

INSERT INTO platform_usage_events(project_id,metric,time_ms,value)
VALUES('ops-proof','network.requests',${now - 60_000},10),('ops-proof','network.requests',${now - 30_000},20);
INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value)
VALUES('ops-proof','files',${now - 60_000},5);
`);

  // Queue counts read the real ledgers.
  const failed = succeed("queue-count-failed");
  assert.equal(failed.total, 5);
  assert.equal(queueCount(failed, "webhooks"), 2);
  assert.equal(queueCount(failed, "vcs"), 1);
  assert.equal(queueCount(failed, "functions"), 1);
  assert.equal(queueCount(failed, "messaging"), 1);
  assert.equal(queueCount(failed, "events"), 0);
  passed("queue_count_failed");

  const processing = succeed("queue-count-processing");
  assert.equal(processing.total, 4);
  assert.equal(queueCount(processing, "webhooks"), 1);
  assert.equal(queueCount(processing, "vcs"), 1);
  assert.equal(queueCount(processing, "functions"), 1);
  assert.equal(queueCount(processing, "messaging"), 1);
  assert.equal(queueCount(processing, "events"), 0);
  passed("queue_count_processing");

  const success = succeed("queue-count-success");
  assert.equal(success.total, 8);
  assert.equal(queueCount(success, "events"), 3);
  assert.equal(queueCount(success, "webhooks"), 2);
  assert.equal(queueCount(success, "vcs"), 1);
  assert.equal(queueCount(success, "functions"), 1);
  assert.equal(queueCount(success, "messaging"), 1);
  passed("queue_count_success");

  // A dry run reports the eligible rows without writing, and --type narrows all.
  const retryDry = succeed("queue-retry", ["webhooks", "--limit", "1", "--dry-run"]);
  assert.equal(retryDry.dryRun, true);
  assert.equal(retryDry.retried, 0);
  assert.equal(retryDry.eligible, 1);
  assert.equal(retryDry.queues[0].eligible, 1);
  assert.equal(retryDry.queues[0].remaining, 2);
  assert.equal(queueCount(succeed("queue-count-failed"), "webhooks"), 2);
  passed("queue_retry_dry_run_does_not_mutate");

  const retryType = succeed("queue-retry", ["all", "--type", "vcs", "--limit", "10", "--dry-run"]);
  assert.deepEqual(retryType.types, ["vcs"]);
  assert.equal(retryType.eligible, 1);
  assert.equal(retryType.retried, 0);
  assert.equal(queueCount(succeed("queue-count-failed"), "webhooks"), 2);
  const conflict = run(binary, ["queue-retry", wrangler, config, state, "webhooks", "--type", "vcs"]);
  assert.notEqual(conflict.status, 0);
  assert.match(conflict.stderr, /cannot be retried as --type vcs/);
  passed("queue_retry_type_filter");

  // Retry is bounded by --limit and idempotent once the ledger is drained.
  const retryFirst = succeed("queue-retry", ["webhooks", "--limit", "1"]);
  assert.equal(retryFirst.retried, 1);
  assert.equal(retryFirst.queues[0].remaining, 1);
  const retrySecond = succeed("queue-retry", ["webhooks", "--limit", "1"]);
  assert.equal(retrySecond.retried, 1);
  assert.equal(retrySecond.queues[0].remaining, 0);
  const retryThird = succeed("queue-retry", ["webhooks", "--limit", "1"]);
  assert.equal(retryThird.retried, 0);
  assert.equal(retryThird.queues[0].remaining, 0);
  passed("queue_retry_bounded_and_idempotent");

  const vcsRetry = succeed("queue-retry", ["vcs", "--limit", "10"]);
  assert.equal(vcsRetry.retried, 1);
  assert.equal(vcsRetry.queues[0].remaining, 0);
  assert.equal(succeed("queue-retry", ["vcs"]).retried, 0);
  passed("queue_retry_vcs");

  const retriedFailed = succeed("queue-count-failed");
  assert.equal(retriedFailed.total, 2);
  assert.equal(queueCount(retriedFailed, "webhooks"), 0);
  assert.equal(queueCount(retriedFailed, "vcs"), 0);
  passed("queue_count_after_retry");

  // Resource gauges are written once per changed value, then not again.
  const stats = succeed("stats-resources", ["--limit", "10"]);
  assert.ok(stats.projects >= 2, "the console project and the seeded project are aggregated");
  assert.equal(stats.gaugesWritten, stats.projects * 14);
  assert.equal(stats.next, "", "a short page ends the cursor");
  const proof = stats.resources.find((resource) => resource.project === "ops-proof");
  assert.ok(proof, "the seeded project is present");
  assert.deepEqual(
    {
      users: proof.users,
      teams: proof.teams,
      sessions: proof.sessions,
      databases: proof.databases,
      collections: proof.collections,
      documents: proof.documents,
      buckets: proof.buckets,
      files: proof.files,
      storage: proof.storage,
      functions: proof.functions,
      sites: proof.sites,
      deployments: proof.deployments,
      messages: proof.messages,
      topics: proof.topics,
    },
    {
      users: 1,
      teams: 1,
      sessions: 1,
      databases: 1,
      collections: 1,
      documents: 1,
      buckets: 1,
      files: 1,
      storage: 100,
      functions: 1,
      sites: 0,
      deployments: 1,
      messages: 3,
      topics: 1,
    },
  );
  const statsAgain = succeed("stats-resources", ["--limit", "10"]);
  assert.equal(statsAgain.gaugesWritten, 0);
  passed("stats_resources_gauges_and_idempotency");

  // A project range narrows the rebuild and keeps the changed-value guard.
  const range = succeed("stats-resources", ["--from", "ops-proof", "--to", "ops-proof", "--limit", "10"]);
  assert.deepEqual(range.range, { from: "ops-proof", to: "ops-proof" });
  assert.equal(range.projects, 1);
  assert.equal(range.resources.length, 1);
  assert.equal(range.resources[0].project, "ops-proof");
  assert.equal(range.gaugesWritten, 0);
  assert.equal(range.next, "");
  const page = succeed("stats-resources", ["--from", "console", "--to", "ops-proof", "--limit", "1"]);
  assert.equal(page.projects, 1);
  assert.equal(page.next, "console");
  const restPage = succeed("stats-resources", ["--after", "console", "--from", "console", "--to", "ops-proof"]);
  assert.equal(restPage.projects, 1);
  assert.equal(restPage.resources[0].project, "ops-proof");
  assert.equal(restPage.next, "");
  const badRange = run(binary, ["stats-resources", wrangler, config, state, "--from", "z", "--to", "a"]);
  assert.notEqual(badRange.status, 0);
  assert.match(badRange.stderr, /--from must not sort after --to/);
  passed("stats_resources_project_range");

  const usage = succeed("usage-setup");
  assert.equal(usage.ready, true);
  const requests = usage.events.find((metric) => metric.metric === "network.requests");
  assert.equal(requests.rows, 2);
  assert.equal(requests.total, 30);
  assert.ok(usage.gauges.some((metric) => metric.metric === "users"));
  passed("usage_setup_summary");

  // Verification reads the same tables, asserts row sanity and fails on findings.
  const usageVerify = succeed("usage-verify");
  assert.equal(usageVerify.ready, true);
  assert.equal(usageVerify.status, "pass");
  assert.equal(usageVerify.events.rows, 2);
  assert.equal(usageVerify.events.metrics, 1);
  assert.equal(usageVerify.events.orphanProjects, 0);
  // `stats-resources` aggregates every project in the page, including the console
  // project, and the scenario above asserts `gaugesWritten === projects * metrics`.
  // Verification therefore reports the same project count, not the seeded subset.
  assert.equal(usageVerify.gauges.projects, stats.projects);
  assert.ok(usageVerify.checks.every((check) => check.status !== "fail"));
  passed("usage_verify_clean");

  wranglerSql(`
INSERT INTO platform_usage_events(project_id,metric,time_ms,value)
VALUES('ops-missing-project','network.requests',0,5);
`);
  const usageFindings = operation("usage-verify");
  assert.notEqual(usageFindings.status, 0);
  assert.equal(usageFindings.payload.status, "fail");
  assert.equal(usageFindings.payload.events.orphanProjects, 1);
  assert.equal(usageFindings.payload.events.invalid, 1);
  assert.ok(usageFindings.payload.checks.some((check) => check.name === "references" && check.status === "warn"));
  assert.ok(usageFindings.payload.checks.some((check) => check.name === "values" && check.status === "fail"));
  passed("usage_verify_reports_findings");

  // The R2 report is read-only and only claims what the deletion ledgers know.
  const r2 = succeed("r2-orphans", ["--limit", "1"]);
  assert.equal(r2.limit, 1);
  const storage = r2.families.find((family) => family.name === "storage");
  assert.equal(storage.present, true);
  assert.equal(storage.rows, 2);
  assert.equal(storage.due, 2);
  assert.equal(storage.collectable, 1);
  assert.equal(storage.blocked, 1);
  assert.deepEqual(storage.sample, ["ops-proof/gc-due"]);
  const uploads = r2.families.find((family) => family.name === "uploads");
  assert.equal(uploads.present, true);
  assert.equal(uploads.rows, 1);
  const builds = r2.families.find((family) => family.name === "builds");
  assert.equal(builds.present, false);
  assert.ok(r2.missingTables.includes("platform_compute_build_objects"));
  assert.deepEqual(r2.undetectable, ["avatars", "videos", "function-inputs"]);
  assert.equal(r2.totals.collectable, 2);
  assert.equal(r2.totals.blocked, 1);
  passed("r2_orphans_report");

  // Variable and health reports never print values.
  const vars = succeed("vars");
  assert.ok(vars.bindings.some((binding) => binding.name === "PLATFORM" && binding.kind === "d1"));
  assert.ok(vars.bindings.some((binding) => binding.name === "FILES" && binding.kind === "r2"));
  const key = vars.variables.find((variable) => variable.name === "_APP_OPENSSL_KEY_V1");
  assert.equal(key.status, "set");
  assert.equal(key.source, "environment");
  assert.equal(key.secret, true);
  const serialized = JSON.stringify(vars);
  assert.ok(!serialized.includes(canary), "vars must not print the encryption key value");
  assert.ok(!serialized.includes(placeholder), "vars must not print a placeholder key value");
  passed("vars_no_secret_values");

  const doctor = succeed("doctor");
  assert.equal(doctor.status, "pass");
  assert.ok(doctor.checks.every((check) => check.status !== "fail"));
  assert.ok(!JSON.stringify(doctor).includes(canary), "doctor must not print the encryption key value");
  passed("doctor_passes_without_secrets");

  const doctorJson = succeed("doctor", ["--json"]);
  assert.equal(doctorJson.format, "json");
  assert.equal(doctorJson.schema, "doctor/v1");
  assert.equal(doctorJson.summary.fail, 0);
  assert.equal(doctorJson.summary.checks, doctorJson.checks.length);
  assert.equal(doctorJson.summary.pass + doctorJson.summary.warn, doctorJson.summary.checks);
  passed("doctor_json_shape");

  const insecure = operation("doctor", [], { _APP_OPENSSL_KEY_V1: placeholder });
  assert.notEqual(insecure.status, 0, "doctor must fail on the shipped placeholder key");
  assert.equal(insecure.payload.status, "fail");
  assert.ok(insecure.payload.checks.some((check) => check.name === "encryption" && check.status === "fail"));
  assert.ok(!JSON.stringify(insecure.payload).includes(placeholder), "doctor must not echo the placeholder key");
  passed("doctor_rejects_insecure_key");

  // Maintenance is bounded at --batch and idempotent when the rows are gone.
  const first = succeed("maintenance", ["--batch", "2"]);
  assert.equal(first.deleted.sessions, 2);
  assert.equal(first.deleted.refresh_nonces, 1);
  assert.equal(first.deleted.file_tokens, 2);
  assert.equal(first.deleted.account_tokens, 1);
  assert.equal(first.deleted.mfa_challenges, 1);
  assert.equal(first.deleted.passkey_challenges, 1);
  assert.equal(first.deleted.passkey_tokens, 1);
  assert.equal(first.deleted.oauth2_flows, 1);
  assert.equal(first.deleted.storage_uploads, 1);
  assert.equal(first.deleted.compute_uploads, 1);
  assert.equal(first.deleted.webhook_deliveries, 2);
  assert.equal(first.deleted.event_log, 1);
  assert.equal(first.deleted.outbox, 1);
  assert.equal(first.r2GcPending.storageR2, 1);
  assert.equal(first.r2GcPending.uploadR2, 1);

  let rows = wranglerSql(`
SELECT
  (SELECT COUNT(*) FROM platform_sessions WHERE id LIKE 'expired-session-%') AS expired_sessions,
  (SELECT COUNT(*) FROM platform_sessions WHERE id='live-session') AS live_sessions,
  (SELECT COUNT(*) FROM platform_outbox WHERE id=9001) AS deleted_event,
  (SELECT COUNT(*) FROM platform_outbox WHERE id=9002) AS protected_event,
  (SELECT COUNT(*) FROM platform_outbox WHERE id=9003) AS recent_event,
  (SELECT COUNT(*) FROM platform_outbox WHERE id=9004) AS pending_event,
  (SELECT COUNT(*) FROM platform_storage_files WHERE id='expired-upload') AS expired_upload,
  (SELECT COUNT(*) FROM platform_storage_files WHERE id='live-upload') AS live_upload,
  (SELECT COUNT(*) FROM platform_compute_uploads WHERE deployment_id='ops-deployment') AS compute_upload
`);
  assert.deepEqual(rows[0], {
    expired_sessions: 1,
    live_sessions: 1,
    deleted_event: 0,
    protected_event: 1,
    recent_event: 1,
    pending_event: 1,
    expired_upload: 0,
    live_upload: 1,
    compute_upload: 0,
  });
  passed("maintenance_bounded_and_reference_safe");

  const second = succeed("maintenance", ["--batch", "2"]);
  assert.equal(second.deleted.sessions, 1);
  for (const [step, value] of Object.entries(second.deleted)) {
    if (step !== "sessions") {
      assert.equal(value, 0, step + " must be drained by the second run");
    }
  }
  const third = succeed("maintenance", ["--batch", "2"]);
  assert.ok(Object.values(third.deleted).every((value) => value === 0));
  passed("maintenance_idempotent");

  // Retention shares the maintenance steps but reports per-table counts and can
  // run as a dry run. Seed fresh rows so maintenance's earlier drains do not
  // decide the result.
  wranglerSql(`
INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors)
VALUES
  ('ops-proof','ops-user','retention-expired-1','${"e".repeat(64)}',${now - 100_000},${now - 3_000},1),
  ('ops-proof','ops-user','retention-expired-2','${"f".repeat(64)}',${now - 100_000},${now - 2_000},1),
  ('ops-proof','ops-user','retention-expired-3','${"0".repeat(64)}',${now - 100_000},${now - 1_000},1);

INSERT INTO platform_webhook_deliveries(id,project_id,webhook_id,outbox_id,event,payload,status,attempts,next_attempt_at_ms,created_at_ms)
VALUES(6,'ops-proof','ops-webhook',9004,'users.ops-user.update','{}','delivered',1,${now},${old});

INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
VALUES
  (9101,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${oldIso}','${oldIso}'),
  (9102,'ops-proof','','users.ops-user.update','user.update','user/ops-user','{}','${oldIso}','${oldIso}');
INSERT INTO platform_event_log(outbox_id,received_at) VALUES(9101,'${oldIso}'),(9102,'${oldIso}');
`);

  const retentionFamily = succeed("retention", ["--dry-run", "--family", "sessions", "--batch", "1"]);
  assert.equal(retentionFamily.mode, "dry-run");
  assert.equal(retentionFamily.tables.length, 1);
  assert.equal(retentionFamily.tables[0].name, "sessions");
  assert.equal(retentionFamily.tables[0].eligible, 1);
  assert.equal(retentionFamily.tables[0].deleted, 0);
  const unknownFamily = run(binary, ["retention", wrangler, config, state, "--family", "nope"]);
  assert.notEqual(unknownFamily.status, 0);
  assert.match(unknownFamily.stderr, /unknown retention family/);
  passed("retention_family_and_batch");

  const retentionDry = succeed("retention", ["--dry-run", "--batch", "2"]);
  assert.equal(retentionDry.mode, "dry-run");
  assert.equal(retentionDry.totals.deleted, 0);
  assert.equal(retentionDry.tables.find((table) => table.name === "sessions").eligible, 2);
  assert.equal(retentionDry.tables.find((table) => table.name === "event_log").eligible, 2);
  assert.equal(retentionDry.tables.find((table) => table.name === "outbox").eligible, 2);
  assert.equal(retentionDry.tables.find((table) => table.name === "webhook_deliveries").eligible, 1);
  const unchanged = wranglerSql(`
SELECT
  (SELECT COUNT(*) FROM platform_sessions) AS sessions,
  (SELECT COUNT(*) FROM platform_outbox WHERE id IN (9101,9102)) AS outbox,
  (SELECT COUNT(*) FROM platform_webhook_deliveries WHERE id=6) AS webhook
`);
  assert.deepEqual(unchanged[0], { sessions: 4, outbox: 2, webhook: 1 });
  passed("retention_dry_run_does_not_mutate");

  const retentionApply = succeed("retention", ["--batch", "2"]);
  assert.equal(retentionApply.mode, "apply");
  assert.equal(retentionApply.tables.find((table) => table.name === "sessions").deleted, 2);
  assert.equal(retentionApply.tables.find((table) => table.name === "event_log").deleted, 2);
  assert.equal(retentionApply.tables.find((table) => table.name === "outbox").deleted, 2);
  assert.equal(retentionApply.tables.find((table) => table.name === "webhook_deliveries").deleted, 1);
  const retentionSecond = succeed("retention", ["--batch", "2"]);
  assert.equal(retentionSecond.tables.find((table) => table.name === "sessions").deleted, 1);
  assert.equal(retentionSecond.totals.deleted, 1);
  const retentionThird = succeed("retention", ["--batch", "2"]);
  assert.equal(retentionThird.totals.deleted, 0);
  assert.ok(retentionThird.tables.every((table) => table.deleted === 0));
  rows = wranglerSql(`
SELECT
  (SELECT COUNT(*) FROM platform_sessions) AS sessions,
  (SELECT COUNT(*) FROM platform_sessions WHERE id='live-session') AS live,
  (SELECT COUNT(*) FROM platform_outbox WHERE id IN (9101,9102)) AS retained_outbox
`);
  assert.deepEqual(rows[0], { sessions: 1, live: 1, retained_outbox: 0 });
  passed("retention_apply_bounded_and_idempotent");

  // An unmigrated database reports zeros, not crashes, and usage-setup refuses
  // to claim a schema that migrations have not created.
  const emptyFailed = succeed("queue-count-failed", [], {}, emptyState);
  assert.equal(emptyFailed.total, 0);
  assert.ok(emptyFailed.missingTables.length > 0);
  const emptyMaintenance = succeed("maintenance", ["--batch", "10"], {}, emptyState);
  assert.ok(Object.values(emptyMaintenance.deleted).every((value) => value === 0));
  assert.ok(emptyMaintenance.skippedTables.length > 0);
  const emptyStats = succeed("stats-resources", [], {}, emptyState);
  assert.equal(emptyStats.projects, 0);
  assert.equal(emptyStats.gaugesWritten, 0);
  assert.equal(emptyStats.next, "");
  const emptyUsage = operation("usage-setup", [], {}, emptyState);
  assert.notEqual(emptyUsage.status, 0);
  assert.equal(emptyUsage.payload.ready, false);
  assert.ok(emptyUsage.payload.missingTables.length > 0);
  passed("empty_database_is_safe");

  process.stdout.write(
    JSON.stringify({ suite: "operations-proof", scope: "local", status: "passed", scenarios }) + "\n",
  );
} finally {
  if (!keep) rmSync(temporary, { recursive: true, force: true });
}