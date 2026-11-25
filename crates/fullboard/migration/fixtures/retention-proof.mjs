// Retention proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/retention-proof.mjs
//
// Applies every D1 migration to an in-memory SQLite database (`node:sqlite`,
// foreign keys enabled) and proves the statements in
// `crates/fullboard/worker/src/retention.rs`, which the Cron matrix reaches
// through the four `workers/maintenance.rs` entry points:
//
//   * each family deletes only rows older than its own window, keeps the row at
//     the exact boundary, and keeps a live row (`processing`, a function job, a
//     non-terminal delivery plan, an active/latest/leased deployment, a pending
//     VCS job, an unconfirmed invite, ...);
//   * every statement is bounded by `LIMIT`; a seeded family larger than the
//     limit is drained over runs, and a replay after the last row is a no-op;
//   * the outbox audit windows are independent from the realtime event window,
//     and a row with a function payload is never deleted;
//   * the avatar and function-input sweeps compare the object key with the D1
//     pointer; the R2 list/delete half needs a bucket binding and is reported
//     as pending here (Miniflare owns that half);
//   * a project delete still cascades through the retention tables; no new
//     foreign key or trigger blocks it.
//
// Set `FULLBOARD_MIGRATIONS_DIR` to replay a different migration directory.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");
const files = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
const migration = files.find((name) => /^\d{4}_retention\.sql$/.test(name));
assert.ok(migration, `the retention migration is missing from ${migrations}`);
assert.ok(files.includes(migration), `${migration} is missing from ${migrations}`);

const source = readFileSync(resolve(here, "../../worker/src/retention.rs"), "utf8").replace(/\s+/g, "");
const NOW = Date.now();
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const iso = (ms) => new Date(ms).toISOString();
const days = (n) => n * DAY;

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

function openDatabase() {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  for (const name of files) {
    db.exec(readFileSync(resolve(migrations, name), "utf8"));
  }
  return db;
}

const db = openDatabase();
const run = (sql, ...args) => db.prepare(sql).run(...args).changes;
const one = (sql, ...args) => db.prepare(sql).get(...args);
const count = (table, where, ...args) => one(`SELECT count(*) AS n FROM ${table} WHERE ${where}`, ...args).n;
const present = (table, where, ...args) => count(table, where, ...args) > 0;

// The source check catches a proof statement that drifted from the Worker.
const documented = (fragment) => {
  const compact = fragment.replace(/\s+/g, "").trim();
  assert.ok(source.includes(compact), `retention.rs no longer contains: ${fragment}`);
};

// ---------------------------------------------------------------------------
// Seed
// ---------------------------------------------------------------------------
const project = "retention-project";
const user = "retention-user";
const user2 = "retention-user-2";
const team = "retention-team";
const functionResource = "retention-function";
const siteResource = "retention-site";
const digest = "a".repeat(64);

db.exec(`
  INSERT INTO platform_projects(id) VALUES ('${project}');
  INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email)
  VALUES ('${project}','${user}',1,0,1,'{}','{}','retention@example.test'),
         ('${project}','${user2}',1,0,1,'{}','{}','retention-2@example.test');
  INSERT INTO platform_teams(project_id,id,name,created_at,updated_at)
  VALUES ('${project}','${team}','Retention', '${iso(NOW - days(2))}','${iso(NOW - days(2))}'),
         ('${project}','team-pending','Pending', '${iso(NOW - days(2))}','${iso(NOW - days(2))}');
  INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at)
  VALUES ('${project}','member-confirmed','${team}','${user}','[]',1,'${iso(NOW - days(2))}','${iso(NOW - days(2))}','${iso(NOW - days(2))}'),
         ('${project}','member-invited','${team}','${user2}','[]',0,'${iso(NOW - days(2))}','${iso(NOW - days(2))}','${iso(NOW - days(2))}'),
         ('${project}','member-pending','team-pending','${user2}','[]',0,'${iso(NOW - days(2))}','${iso(NOW - days(2))}','${iso(NOW - days(2))}');
  INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence)
  VALUES ('${project}','function','${functionResource}','function-seq'),
         ('${project}','site','${siteResource}','site-seq');
  INSERT INTO platform_webhooks(project_id,id,sequence,name,url,events,secret,created_at,created_at_ms,updated_at)
  VALUES ('${project}','webhook-retention',1,'retention','https://example.test/hook','[]','sealed',
          '${iso(NOW - days(2))}',${NOW - days(2)},'${iso(NOW - days(2))}');
`);

// ---------------------------------------------------------------------------
// 1. Outbox: event window, audit windows, payload guard, bound and replay
// ---------------------------------------------------------------------------
const outbox = (id, { audit = "", project: owner = project, dispatched, payload = "{}", event = "" } = {}) => {
  db.prepare(
    `INSERT INTO platform_outbox(id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,dispatched_at)
     VALUES(?1,?2,'',?3,?4,'',?5,?6,?7)`,
  ).run(id, owner, event, audit, payload, iso(NOW - days(30)), dispatched ?? null);
};
const outboxOld = 9001;
const outboxNew = 9002;
const outboxPending = 9003;
const outboxAudit10 = 9004;
const outboxAudit20 = 9005;
const outboxAuditBoundary = 9006;
const outboxConsole = 9007;
const outboxConsoleOld = 9008;
const outboxPayload = 9009;
outbox(outboxOld, { dispatched: iso(NOW - days(8)) });
outbox(outboxNew, { dispatched: iso(NOW - days(1)) });
outbox(outboxPending);
outbox(outboxAudit10, { audit: "user.update", dispatched: iso(NOW - days(10)) });
outbox(outboxAudit20, { audit: "user.update", dispatched: iso(NOW - days(20)) });
outbox(outboxAuditBoundary, { audit: "user.update", dispatched: iso(NOW - days(14)) });
outbox(outboxConsole, { audit: "project.delete", project: "console", dispatched: iso(NOW - days(20)) });
outbox(outboxConsoleOld, { audit: "project.delete", project: "console", dispatched: iso(NOW - days(200)) });
outbox(outboxPayload, { dispatched: iso(NOW - days(8)) });
db.prepare("INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body) VALUES(?1,?2,'users.create','{}')")
  .run(outboxPayload, project);
db.prepare("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(?1,?2)").run(outboxOld, iso(NOW - days(8)));
db.prepare("INSERT INTO platform_event_log(outbox_id,received_at) VALUES(?1,?2)").run(outboxPayload, iso(NOW - days(8)));

const EVENT_SWEEP = `DELETE FROM platform_outbox WHERE id IN (
  SELECT o.id FROM platform_outbox o
  WHERE o.audit_event='' AND o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
    AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
  ORDER BY o.dispatched_at,o.id LIMIT ?2)`;
const EVENT_LOG_OLD = `DELETE FROM platform_event_log WHERE outbox_id IN (
  SELECT o.id FROM platform_outbox o
  WHERE o.audit_event='' AND o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
    AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
  ORDER BY o.dispatched_at,o.id LIMIT ?2)`;
const AUDIT_SWEEP = `DELETE FROM platform_outbox WHERE id IN (
  SELECT o.id FROM platform_outbox o
  WHERE o.audit_event<>'' AND o.project_id<>'console' AND o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
    AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
  ORDER BY o.dispatched_at,o.id LIMIT ?2)`;
const AUDIT_CONSOLE_SWEEP = `DELETE FROM platform_outbox WHERE id IN (
  SELECT o.id FROM platform_outbox o
  WHERE o.audit_event<>'' AND o.project_id='console' AND o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
    AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
  ORDER BY o.dispatched_at,o.id LIMIT ?2)`;
documented("SELECT o.id FROM platform_outbox o");
documented("DELETE FROM platform_outbox WHERE id IN ({deletable})");
documented("o.audit_event<>'' AND o.project_id='console'");

assert.equal(run(EVENT_LOG_OLD, iso(NOW - days(7)), 100), 1);
assert.equal(run(EVENT_SWEEP, iso(NOW - days(7)), 100), 1);
assert.equal(present("platform_outbox", "id=?", outboxOld), false);
assert.equal(present("platform_event_log", "outbox_id=?", outboxOld), false);
assert.equal(present("platform_outbox", "id=?", outboxPayload), true, "a function payload row must survive");
assert.equal(present("platform_event_log", "outbox_id=?", outboxPayload), true);
assert.equal(present("platform_outbox", "id=?", outboxNew), true);
assert.equal(present("platform_outbox", "id=?", outboxPending), true);
assert.equal(present("platform_outbox", "id=?", outboxAudit10), true, "the event window must not delete audit rows");
assert.equal(run(AUDIT_SWEEP, iso(NOW - days(14)), 100), 1);
assert.equal(present("platform_outbox", "id=?", outboxAudit20), false);
assert.equal(present("platform_outbox", "id=?", outboxAudit10), true);
assert.equal(present("platform_outbox", "id=?", outboxAuditBoundary), true, "the exact boundary is kept");
assert.equal(present("platform_outbox", "id=?", outboxConsole), true);
assert.equal(run(AUDIT_CONSOLE_SWEEP, iso(NOW - days(180)), 100), 1);
assert.equal(present("platform_outbox", "id=?", outboxConsoleOld), false);
assert.equal(present("platform_outbox", "id=?", outboxConsole), true);

for (let index = 0; index < 5; index += 1) {
  outbox(9100 + index, { dispatched: iso(NOW - days(8)) });
}
assert.equal(run(EVENT_SWEEP, iso(NOW - days(7)), 2), 2);
assert.equal(count("platform_outbox", "id BETWEEN 9100 AND 9104"), 3);
assert.equal(run(EVENT_SWEEP, iso(NOW - days(7)), 2), 2);
assert.equal(run(EVENT_SWEEP, iso(NOW - days(7)), 2), 1);
assert.equal(run(EVENT_SWEEP, iso(NOW - days(7)), 2), 0, "a replay after the last row is a no-op");
pass("outbox event/audit windows, boundary, payload guard, bound and replay");
assert.match(EVENT_SWEEP, /LIMIT \?2\)$/);

// ---------------------------------------------------------------------------
// 2. Auth state: sessions, nonces, tokens, challenges, devices
// ---------------------------------------------------------------------------
const session = (id, expires) =>
  db.prepare(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?1,?2,?3,?4,?5,?6,1)",
  ).run(project, user, id, `${id}${"0".repeat(64)}`.slice(0, 64), NOW - days(2), expires);
session("session-old", NOW - HOUR);
session("session-new", NOW + DAY);
session("session-refresh-old", NOW + DAY);
session("session-refresh-new", NOW + DAY);
db.prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?1,?2,?3,?4,?5)")
  .run(project, user, "session-refresh-old", "nonce-old", NOW - HOUR);
db.prepare("INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms) VALUES(?1,?2,?3,?4,?5)")
  .run(project, user, "session-refresh-new", "nonce-new", NOW + DAY);
const fileToken = (id, expires) =>
  db.prepare(
    `INSERT INTO platform_file_tokens(project_id,id,bucket_id,file_id,resource_internal_id,issued_at,expires_at_ms,response)
     VALUES(?1,?2,'default','file','resource',?3,?4,'{}')`,
  ).run(project, id, NOW - days(2), expires);
fileToken("token-old", NOW - HOUR);
fileToken("token-new", NOW + DAY);
fileToken("token-null", null);
const accountToken = (id, kind, expires) =>
  db.prepare(
    `INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response)
     VALUES(?1,?2,?3,?4,?5,'retention@example.test',?6,'{}')`,
  ).run(project, user, id, kind, digest, expires);
accountToken("recovery-old", "recovery", NOW - HOUR);
accountToken("recovery-new", "recovery", NOW + DAY);
accountToken("verify-old", "verification", NOW - HOUR);
const challenge = (id, expires) =>
  db.prepare(
    "INSERT INTO platform_mfa_challenges(project_id,user_id,id,factor,created_at_ms,expires_at_ms) VALUES(?1,?2,?3,'totp',?4,?5)",
  ).run(project, user, id, NOW - days(2), expires);
challenge("mfa-old", NOW - HOUR);
challenge("mfa-new", NOW + DAY);
const passkeyChallenge = (id, expires) =>
  db.prepare(
    `INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)
     VALUES(?1,?2,?3,'challenge',?4)`,
  ).run(project, id, digest, expires);
passkeyChallenge("passkey-challenge-old", NOW - HOUR);
passkeyChallenge("passkey-challenge-new", NOW + DAY);
const passkeyToken = (id, expires) =>
  db.prepare("INSERT INTO platform_passkey_tokens(project_id,user_id,id,proof_digest,expires_at_ms) VALUES(?1,?2,?3,?4,?5)")
    .run(project, user, id, digest, expires);
passkeyToken("passkey-token-old", NOW - HOUR);
passkeyToken("passkey-token-new", NOW + DAY);
const oauthFlow = (nonce, expires) =>
  db.prepare(
    `INSERT INTO platform_oauth2_flows(project_id,provider,nonce,state_digest,provider_revision,callback_uri,scopes,expires_at_ms)
     VALUES(?1,'github',?2,'state','1','https://example.test/callback','[]',?3)`,
  ).run(project, nonce, expires);
oauthFlow("flow-old", NOW - HOUR);
oauthFlow("flow-new", NOW + DAY);
const oauthProof = (id, expires) =>
  db.prepare(
    `INSERT INTO platform_oauth2_login_proofs(project_id,user_id,id,proof_digest,created_at_ms,expires_at_ms)
     VALUES(?1,?2,?3,?4,?5,?6)`,
  ).run(project, user, id, `${id}${"0".repeat(64)}`.slice(0, 64), NOW - days(2), expires);
oauthProof("proof-old", NOW - HOUR);
oauthProof("proof-new", NOW + DAY);
const pkce = (nonce, expires) =>
  db.prepare("INSERT INTO platform_vcs_pkce(project_id,nonce,provider,verifier,created_at,expires_at_ms) VALUES(?1,?2,'github','v',?3,?4)")
    .run(project, nonce, iso(NOW - days(2)), expires);
pkce("pkce-old", NOW - HOUR);
pkce("pkce-new", NOW + DAY);
const lock = (key, expires) =>
  db.prepare("INSERT INTO platform_vcs_state_locks(project_id,lock_key,claim,created_at,expires_at_ms) VALUES(?1,?2,'claim',?3,?4)")
    .run(project, key, iso(NOW - days(2)), expires);
lock("lock-old", NOW - HOUR);
lock("lock-new", NOW + DAY);
const device = (id, active, updated, metadata) =>
  db.prepare(
    `INSERT INTO platform_auth_devices(project_id,id,secret_digest,created_at_ms,updated_at_ms,expires_at_ms,
       active_user_id,active_session_id,client_metadata)
     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)`,
  ).run(project, id, digest, NOW - days(10), updated, NOW + DAY, active ? user : null, active ? "session-new" : null, metadata);
device("device-anon-old", false, NOW - days(2), '{"ip":"1.2.3.4","userAgent":"proof"}');
device("device-anon-new", false, NOW - HOUR, '{"ip":"1.2.3.4","userAgent":"proof"}');
device("device-active-old", true, NOW - days(2), '{"ip":"1.2.3.4","userAgent":"proof"}');

const AUTH_SWEEPS = [
  { label: "session", sql: `DELETE FROM platform_sessions WHERE rowid IN (SELECT rowid FROM platform_sessions WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_sessions", column: "id", oldId: "session-old", newId: "session-new" },
  { label: "refresh", sql: `DELETE FROM platform_session_refresh WHERE rowid IN (SELECT rowid FROM platform_session_refresh WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_session_refresh", column: "session_id", oldId: "session-refresh-old", newId: "session-refresh-new" },
  { label: "file token", sql: `DELETE FROM platform_file_tokens WHERE rowid IN (SELECT rowid FROM platform_file_tokens WHERE expires_at_ms IS NOT NULL AND expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_file_tokens", column: "id", oldId: "token-old", newId: "token-new" },
  { label: "account token", sql: `DELETE FROM platform_account_tokens WHERE rowid IN (SELECT rowid FROM platform_account_tokens WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_account_tokens", column: "id", oldId: "recovery-old", newId: "recovery-new", expected: 2 },
  { label: "MFA challenge", sql: `DELETE FROM platform_mfa_challenges WHERE rowid IN (SELECT rowid FROM platform_mfa_challenges WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_mfa_challenges", column: "id", oldId: "mfa-old", newId: "mfa-new" },
  { label: "passkey challenge", sql: `DELETE FROM platform_passkey_challenges WHERE rowid IN (SELECT rowid FROM platform_passkey_challenges WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_passkey_challenges", column: "id", oldId: "passkey-challenge-old", newId: "passkey-challenge-new" },
  { label: "passkey token", sql: `DELETE FROM platform_passkey_tokens WHERE rowid IN (SELECT rowid FROM platform_passkey_tokens WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_passkey_tokens", column: "id", oldId: "passkey-token-old", newId: "passkey-token-new" },
  { label: "OAuth2 flow", sql: `DELETE FROM platform_oauth2_flows WHERE rowid IN (SELECT rowid FROM platform_oauth2_flows WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_oauth2_flows", column: "nonce", oldId: "flow-old", newId: "flow-new" },
  { label: "OAuth2 proof", sql: `DELETE FROM platform_oauth2_login_proofs WHERE rowid IN (SELECT rowid FROM platform_oauth2_login_proofs WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_oauth2_login_proofs", column: "id", oldId: "proof-old", newId: "proof-new" },
  { label: "VCS PKCE", sql: `DELETE FROM platform_vcs_pkce WHERE rowid IN (SELECT rowid FROM platform_vcs_pkce WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_vcs_pkce", column: "nonce", oldId: "pkce-old", newId: "pkce-new" },
  { label: "VCS state lock", sql: `DELETE FROM platform_vcs_state_locks WHERE rowid IN (SELECT rowid FROM platform_vcs_state_locks WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`, table: "platform_vcs_state_locks", column: "lock_key", oldId: "lock-old", newId: "lock-new" },
];
for (const entry of AUTH_SWEEPS) {
  documented(entry.sql);
  assert.match(entry.sql, /LIMIT \?2\)$/, `${entry.label} is not bounded`);
  assert.equal(run(entry.sql, NOW, 500), entry.expected ?? 1, `${entry.label} did not delete exactly the expired rows`);
  assert.equal(present(entry.table, `${entry.column}=?`, entry.oldId), false, `${entry.label} kept the expired row`);
  assert.equal(present(entry.table, `${entry.column}=?`, entry.newId), true, `${entry.label} deleted the live row`);
}
assert.equal(present("platform_file_tokens", "id=?", "token-null"), true, "a token without an expiry is never selected");
assert.equal(present("platform_account_tokens", "id=?", "verify-old"), false);

const DEVICE_METADATA = `UPDATE platform_auth_devices SET client_metadata='{}'
WHERE rowid IN (
  SELECT rowid FROM platform_auth_devices
  WHERE active_user_id IS NULL AND client_metadata<>'{}' AND updated_at_ms<?1
  ORDER BY updated_at_ms LIMIT ?2)`;
documented(DEVICE_METADATA);
assert.equal(run(DEVICE_METADATA, NOW - DAY, 500), 1);
assert.equal(one("SELECT client_metadata AS m FROM platform_auth_devices WHERE id='device-anon-old'").m, "{}");
assert.equal(one("SELECT client_metadata AS m FROM platform_auth_devices WHERE id='device-anon-new'").m, '{"ip":"1.2.3.4","userAgent":"proof"}');
assert.equal(one("SELECT client_metadata AS m FROM platform_auth_devices WHERE id='device-active-old'").m, '{"ip":"1.2.3.4","userAgent":"proof"}');
pass("auth state families: expiry boundary, live rows, device metadata");

// Batch bound and replay on sessions.
for (let index = 0; index < 3; index += 1) session(`session-batch-${index}`, NOW - HOUR);
const SESSION_SWEEP = AUTH_SWEEPS[0].sql;
assert.equal(run(SESSION_SWEEP, NOW, 2), 2);
assert.equal(run(SESSION_SWEEP, NOW, 2), 1);
assert.equal(run(SESSION_SWEEP, NOW, 2), 0);
pass("session sweep is bounded and replay-safe");

// ---------------------------------------------------------------------------
// 3. Delivery journals, messages, VCS, transfers, migrations, notifications
// ---------------------------------------------------------------------------
const message = (id, sequence, status, updated, provider = "email") =>
  db.prepare(
    `INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data)
     VALUES(?1,?2,?3,?4,?5,?6,?7,'{}')`,
  ).run(project, id, sequence, iso(NOW - days(60)), iso(updated), provider, status);
message("message-old", 9101, "sent", NOW - days(40));
message("message-new", 9102, "sent", NOW - days(1));
message("message-draft", 9103, "draft", NOW - days(40));
message("message-processing", 9104, "processing", NOW - days(40));
message("message-live-plan", 9105, "sent", NOW - days(40));
message("message-scheduled", 9106, "sent", NOW - days(40));
const plan = (messageId, sequence, phase, touched) =>
  db.prepare(
    "INSERT INTO platform_messaging_delivery_plans(project_id,message_id,message_sequence,phase,touched_at_ms) VALUES(?1,?2,?3,?4,?5)",
  ).run(project, messageId, sequence, phase, touched);
plan("message-old", 9101, "ready", NOW - days(8));
plan("message-new", 9102, "ready", NOW - days(1));
plan("message-live-plan", 9105, "topics", NOW - days(8));
db.prepare(
  `INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_updated_at,schedule,active,created_at,updated_at)
   VALUES('schedule-message','${project}','message','message-scheduled','${iso(NOW - days(40))}','',0,'${iso(NOW - days(40))}','${iso(NOW - days(40))}')`,
).run();

const PLAN_SWEEP = `DELETE FROM platform_messaging_delivery_plans WHERE rowid IN (
  SELECT p.rowid FROM platform_messaging_delivery_plans p
  JOIN platform_messaging_messages m ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
  WHERE p.phase IN ('ready','failed') AND m.status IN ('sent','failed') AND p.touched_at_ms<?1
  ORDER BY p.touched_at_ms LIMIT ?2)`;
const MESSAGE_SWEEP = `DELETE FROM platform_messaging_messages WHERE rowid IN (
  SELECT m.rowid FROM platform_messaging_messages m
  WHERE m.status IN ('sent','failed') AND m.updated_at<?1
    AND NOT EXISTS (SELECT 1 FROM platform_messaging_delivery_plans p
                    WHERE (p.project_id,p.message_id,p.message_sequence)=(m.project_id,m.id,m.sequence)
                      AND p.phase NOT IN ('ready','failed'))
    AND NOT EXISTS (SELECT 1 FROM platform_schedules s
                    WHERE s.project_id=m.project_id AND s.resource_type='message' AND s.resource_id=m.id)
  ORDER BY m.updated_at,m.sequence LIMIT ?2)`;
documented(PLAN_SWEEP);
documented(MESSAGE_SWEEP);
assert.equal(run(PLAN_SWEEP, NOW - days(7), 500), 1);
assert.equal(present("platform_messaging_delivery_plans", "message_id='message-new'"), true, "a terminal plan inside the window stays");
assert.equal(run(MESSAGE_SWEEP, iso(NOW - days(30)), 500), 1);
assert.equal(present("platform_messaging_messages", "id='message-old'"), false);
assert.equal(present("platform_messaging_messages", "id='message-new'"), true);
assert.equal(present("platform_messaging_messages", "id='message-draft'"), true);
assert.equal(present("platform_messaging_messages", "id='message-processing'"), true);
assert.equal(present("platform_messaging_messages", "id='message-live-plan'"), true, "a non-terminal delivery plan keeps its message");
assert.equal(present("platform_messaging_messages", "id='message-scheduled'"), true, "a schedule keeps its message");

let nextWebhookOutbox = 9500;
const webhook = (status, created) =>
  db.prepare(
    `INSERT INTO platform_webhook_deliveries(project_id,webhook_id,outbox_id,event,payload,status,next_attempt_at_ms,created_at_ms)
     VALUES(?1,'webhook-retention',?2,'', '{}',?3,0,?4)`,
  ).run(project, nextWebhookOutbox++, status, created);
const webhookRows = [
  ["webhook-old", "delivered", NOW - days(8)],
  ["webhook-new", "delivered", NOW - days(1)],
  ["webhook-pending", "pending", NOW - days(10)],
  ["webhook-ancient", "pending", NOW - days(40)],
  ["webhook-sending", "sending", NOW - days(1)],
];
const webhookIds = new Map();
for (const [id, status, created] of webhookRows) {
  webhook(status, created);
  webhookIds.set(id, Number(one("SELECT max(id) AS id FROM platform_webhook_deliveries").id));
}
const WEBHOOK_SWEEP = `DELETE FROM platform_webhook_deliveries WHERE rowid IN (
  SELECT rowid FROM platform_webhook_deliveries
  WHERE status IN ('delivered','failed','skipped') AND created_at_ms<?1
  ORDER BY created_at_ms LIMIT ?2)`;
const WEBHOOK_PENDING = `DELETE FROM platform_webhook_deliveries WHERE rowid IN (
  SELECT rowid FROM platform_webhook_deliveries
  WHERE status IN ('pending','sending') AND created_at_ms<?1
  ORDER BY created_at_ms LIMIT ?2)`;
documented(WEBHOOK_SWEEP);
documented(WEBHOOK_PENDING);
assert.equal(run(WEBHOOK_SWEEP, NOW - days(7), 500), 1);
assert.equal(run(WEBHOOK_PENDING, NOW - days(30), 500), 1);
assert.equal(present("platform_webhook_deliveries", "id=?", webhookIds.get("webhook-old")), false);
assert.equal(present("platform_webhook_deliveries", "id=?", webhookIds.get("webhook-new")), true);
assert.equal(present("platform_webhook_deliveries", "id=?", webhookIds.get("webhook-pending")), true);
assert.equal(present("platform_webhook_deliveries", "id=?", webhookIds.get("webhook-ancient")), false);
assert.equal(present("platform_webhook_deliveries", "id=?", webhookIds.get("webhook-sending")), true);
for (let index = 0; index < 3; index += 1) webhook("delivered", NOW - days(8));
assert.equal(run(WEBHOOK_SWEEP, NOW - days(7), 2), 2);
assert.equal(run(WEBHOOK_SWEEP, NOW - days(7), 2), 1);
assert.equal(run(WEBHOOK_SWEEP, NOW - days(7), 2), 0);
pass("delivery plans and webhook deliveries: terminal windows, live plans, bound, replay");

const vcsJob = (id, status, finished) =>
  db.prepare(
    `INSERT INTO platform_vcs_jobs(project_id,id,provider,kind,payload,status,finished_at_ms,created_at,updated_at)
     VALUES(?1,?2,'github','webhook','{}',?3,?4,?5,?5)`,
  ).run(project, id, status, finished, iso(NOW - days(40)));
vcsJob("vcs-old", "done", NOW - days(8));
vcsJob("vcs-new", "done", NOW - days(1));
vcsJob("vcs-processing", "processing", null);
vcsJob("vcs-failed", "failed", NOW - days(8));
const VCS_SWEEP = `DELETE FROM platform_vcs_jobs WHERE rowid IN (
  SELECT rowid FROM platform_vcs_jobs
  WHERE status IN ('done','failed') AND finished_at_ms IS NOT NULL AND finished_at_ms<?1
  ORDER BY finished_at_ms LIMIT ?2)`;
documented(VCS_SWEEP);
assert.equal(run(VCS_SWEEP, NOW - days(7), 500), 2);
assert.equal(present("platform_vcs_jobs", "id='vcs-old'"), false);
assert.equal(present("platform_vcs_jobs", "id='vcs-new'"), true);
assert.equal(present("platform_vcs_jobs", "id='vcs-processing'"), true);

db.prepare(
  `INSERT INTO platform_project_transfers(id,project_id,sender_team_id,sender_team_sequence,expires_at,expires_at_ms,created_at,updated_at)
   VALUES('transfer-old',?1,'sender','1',?2,?3,?4,?4),('transfer-new',?1,'sender','1',?5,?6,?4,?4)`,
).run(project, iso(NOW - days(2)), NOW - days(2), iso(NOW - days(10)), iso(NOW + DAY), NOW + DAY);
const TRANSFER_SWEEP = `DELETE FROM platform_project_transfers WHERE rowid IN (
  SELECT rowid FROM platform_project_transfers WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)`;
documented(TRANSFER_SWEEP);
assert.equal(run(TRANSFER_SWEEP, NOW, 500), 1);
assert.equal(present("platform_project_transfers", "id='transfer-old'"), false);
assert.equal(present("platform_project_transfers", "id='transfer-new'"), true);

const migrationRow = (id, sequence, status, updated, claimUntil = 0) =>
  db.prepare(
    `INSERT INTO platform_migrations(project_id,id,sequence,status,stage,source,created_at,updated_at,claim_until_ms,idempotency_key,response)
     VALUES(?1,?2,?3,?4,'stage','provider',?5,?5,?6,?7,'{}')`,
  ).run(project, id, sequence, status, iso(updated), claimUntil, `key-${id}`);
migrationRow("migration-old", 9701, "completed", NOW - days(40));
migrationRow("migration-new", 9702, "completed", NOW - days(1));
migrationRow("migration-processing", 9703, "processing", NOW - days(40));
migrationRow("migration-claimed", 9704, "completed", NOW - days(40), NOW + HOUR);
const MIGRATION_SWEEP = `DELETE FROM platform_migrations WHERE rowid IN (
  SELECT rowid FROM platform_migrations
  WHERE status IN ('failed','completed') AND updated_at<?1 AND claim_until_ms<=?2
  ORDER BY updated_at LIMIT ?3)`;
documented(MIGRATION_SWEEP);
assert.equal(run(MIGRATION_SWEEP, iso(NOW - days(30)), NOW, 500), 1);
assert.equal(present("platform_migrations", "id='migration-old'"), false);
assert.equal(present("platform_migrations", "id='migration-new'"), true);
assert.equal(present("platform_migrations", "id='migration-processing'"), true);
assert.equal(present("platform_migrations", "id='migration-claimed'"), true, "a live claim keeps its row");

const notification = (id, target, createdAt, read = 1) =>
  db.prepare(
    `INSERT INTO platform_notifications(project_id,target_project_id,id,resource_type,resource_id,title,body,read,created_at,updated_at)
     VALUES('console',?1,?2,'user',?2,'t','b',?3,?4,?4)`,
  ).run(target, id, read, iso(createdAt));
notification("notification-old", project, NOW - days(100));
notification("notification-new", project, NOW - days(10));
notification("notification-dangling-old", "deleted-project", NOW - days(2));
notification("notification-dangling-new", "deleted-project", NOW - HOUR);
notification("notification-target-live", project, NOW - days(10));
const NOTIFICATION_SWEEP = `DELETE FROM platform_notifications WHERE sequence IN (
  SELECT n.sequence FROM platform_notifications n
  WHERE n.created_at<?1
     OR (n.target_project_id<>'' AND n.created_at<?2 AND NOT EXISTS (
             SELECT 1 FROM platform_projects p WHERE p.id=n.target_project_id))
  ORDER BY n.created_at,n.sequence LIMIT ?3)`;
documented(NOTIFICATION_SWEEP);
assert.equal(run(NOTIFICATION_SWEEP, iso(NOW - days(90)), iso(NOW - DAY), 500), 2);
assert.equal(present("platform_notifications", "id='notification-old'"), false);
assert.equal(present("platform_notifications", "id='notification-new'"), true);
assert.equal(present("platform_notifications", "id='notification-dangling-old'"), false);
assert.equal(present("platform_notifications", "id='notification-dangling-new'"), true);
assert.equal(present("platform_notifications", "id='notification-target-live'"), true);

db.exec(`
  INSERT INTO platform_team_invite_mail(project_id,membership_id,revision,destination,digest,content,state,attempt_at_ms)
  VALUES ('${project}','member-confirmed','rev','invitee@example.test','${digest}','{}','sent',${NOW - days(2)}),
         ('${project}','member-invited','rev','invitee@example.test','${digest}','{}','sent',${NOW - days(2)}),
         ('${project}','member-pending','rev','invitee@example.test','${digest}','{}','pending',${NOW - days(2)});
`);
const INVITE_SANITIZE = `UPDATE platform_team_invite_mail SET destination='',content='{}'
WHERE rowid IN (
  SELECT rowid FROM platform_team_invite_mail
  WHERE state IN ('sent','failed') AND attempt_at_ms IS NOT NULL AND attempt_at_ms<?1
    AND (destination<>'' OR content<>'{}')
  ORDER BY attempt_at_ms LIMIT ?2)`;
const INVITE_DELETE = `DELETE FROM platform_team_invite_mail WHERE rowid IN (
  SELECT q.rowid FROM platform_team_invite_mail q
  JOIN platform_memberships m ON (m.project_id,m.id)=(q.project_id,q.membership_id)
  WHERE m.confirmed=1 AND q.state IN ('sent','failed') AND q.attempt_at_ms IS NOT NULL AND q.attempt_at_ms<?1
  ORDER BY q.attempt_at_ms LIMIT ?2)`;
documented(INVITE_SANITIZE);
documented(INVITE_DELETE);
assert.equal(run(INVITE_SANITIZE, NOW - DAY, 500), 2);
assert.equal(present("platform_team_invite_mail", "membership_id='member-confirmed'"), true);
assert.equal(one("SELECT destination AS d FROM platform_team_invite_mail WHERE membership_id='member-invited'").d, "");
assert.equal(present("platform_team_invite_mail", "membership_id='member-pending' AND state='pending'"), true);
assert.equal(run(INVITE_DELETE, NOW - DAY, 500), 1);
assert.equal(present("platform_team_invite_mail", "membership_id='member-confirmed'"), false);
assert.equal(present("platform_team_invite_mail", "membership_id='member-invited'"), true);
pass("VCS jobs, transfers, migrations, notifications and invite mail");

// ---------------------------------------------------------------------------
// 4. Logs, usage, compute and object pointers
// ---------------------------------------------------------------------------
const usage = (time) =>
  db.prepare("INSERT INTO platform_usage_events(project_id,metric,time_ms,value,dimensions) VALUES(?1,'requests',?2,1,'{}')")
    .run(project, time);
usage(NOW - days(200));
usage(NOW - days(1));
for (let index = 0; index < 4; index += 1) usage(NOW - days(200));
const USAGE_SWEEP = `DELETE FROM platform_usage_events WHERE rowid IN (
  SELECT rowid FROM platform_usage_events WHERE time_ms<?1 ORDER BY time_ms LIMIT ?2)`;
documented(USAGE_SWEEP);
assert.equal(run(USAGE_SWEEP, NOW - days(180), 2), 2);
assert.equal(run(USAGE_SWEEP, NOW - days(180), 2), 2);
assert.equal(run(USAGE_SWEEP, NOW - days(180), 2), 1);
assert.equal(run(USAGE_SWEEP, NOW - days(180), 2), 0);
assert.equal(count("platform_usage_events", "metric='requests' AND time_ms>?", NOW - days(180)), 1);

const siteLog = (id, created) =>
  db.prepare(
    `INSERT INTO platform_site_logs(project_id,site_id,site_sequence,id,source_order,created_at_ms,response)
     VALUES(?1,'${siteResource}','site-seq',?2,?3,?4,'{}')`,
  ).run(project, id, Number(id.slice(-1)) || 1, created);
siteLog("site-log-old", NOW - days(20));
siteLog("site-log-new", NOW - days(1));
const SITE_SWEEP = `DELETE FROM platform_site_logs WHERE sequence IN (
  SELECT sequence FROM platform_site_logs WHERE created_at_ms<?1 ORDER BY created_at_ms,sequence LIMIT ?2)`;
documented(SITE_SWEEP);
assert.equal(run(SITE_SWEEP, NOW - days(14), 500), 1);
assert.equal(present("platform_site_logs", "id='site-log-old'"), false);
assert.equal(present("platform_site_logs", "id='site-log-new'"), true);

const execution = (id, sequence, created) =>
  db.prepare(
    `INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
     VALUES(?1,'${functionResource}','function-seq',?2,?3,?4,'{}')`,
  ).run(project, id, created, sequence);
execution("execution-old", 9801, NOW - days(20));
execution("execution-new", 9802, NOW - days(1));
execution("execution-live", 9803, NOW - days(20));
db.prepare("INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms) VALUES(?1,?2,?3)")
  .run(project, "execution-live", NOW + HOUR);
db.prepare(
  `INSERT INTO platform_function_jobs(project_id,execution_id,due_at_ms,input_digest,actor_id)
   VALUES(?1,?2,?3,?4,'')`,
).run(project, "execution-live", NOW, digest);
const EXECUTION_SWEEP = `DELETE FROM platform_function_executions WHERE sequence IN (
  SELECT e.sequence FROM platform_function_executions e
  WHERE e.created_at_ms<?1
    AND NOT EXISTS (SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(e.project_id,e.id))
  ORDER BY e.created_at_ms,e.sequence LIMIT ?2)`;
documented(EXECUTION_SWEEP);
assert.equal(run(EXECUTION_SWEEP, NOW - days(14), 500), 1);
assert.equal(present("platform_function_executions", "id='execution-old'"), false);
assert.equal(present("platform_function_executions", "id='execution-new'"), true);
assert.equal(present("platform_function_executions", "id='execution-live'"), true, "a function job keeps its execution");

const computeDeployment = (id, resource, status, created) =>
  db.prepare(
    `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status)
     VALUES(?1,?2,'function',?3,?4,?4,?5,?6)`,
  ).run(project, id, resource, `${resource}-seq`, created, status);
const upload = (deployment, parts, received) =>
  db.prepare(
    `INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,received,options,created_at_ms)
     VALUES(?1,?2,100,?3,?4,'{}',?5)`,
  ).run(project, deployment, parts, received, NOW - days(40));
for (const [id, active, latest] of [
  ["deployment-failed", "", ""],
  ["deployment-new", "", ""],
  ["deployment-active", "deployment-active", ""],
  ["deployment-latest", "", "deployment-latest"],
  ["deployment-leased", "", ""],
  ["deployment-building", "", ""],
]) {
  const resource = `${id}-resource`;
  db.prepare("INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?1,'function',?2,?3)")
    .run(project, resource, `${resource}-seq`);
  computeDeployment(id, resource, id === "deployment-building" ? "building" : "failed", id === "deployment-new" ? NOW - DAY : NOW - days(40));
  if (active) db.prepare("UPDATE platform_compute_resources SET active_deployment_id=?3 WHERE project_id=?1 AND id=?2").run(project, resource, active);
  if (latest) db.prepare("UPDATE platform_compute_resources SET document=json_set(document,'$.latestDeploymentId',?3) WHERE project_id=?1 AND id=?2").run(project, resource, latest);
}
upload("deployment-failed", 2, 1);
upload("deployment-building", 2, 1);
db.prepare("INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?1,'function','deployment-ready-file-resource','deployment-ready-file-resource-seq')")
  .run(project);
db.prepare(
  `INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status)
   VALUES(?1,'deployment-ready-file','function','deployment-ready-file-resource','deployment-ready-file-resource-seq','deployment-ready-file-resource-seq',?2,'failed')`,
).run(project, NOW - days(40));
db.prepare(
  `INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,received,options,created_at_ms)
   VALUES(?1,'deployment-ready-file',100,2,2,'{}',?2)`,
).run(project, NOW - days(40));
upload("deployment-leased", 2, 1);
db.prepare(
  `INSERT INTO platform_compute_build_intents(project_id,deployment_id,created_at_ms,lease,lease_until_ms)
   VALUES(?1,'deployment-leased',?2,'lease',?3)`,
).run(project, NOW - days(1), NOW + HOUR);

const UPLOAD_SWEEP = `DELETE FROM platform_compute_uploads WHERE rowid IN (
  SELECT u.rowid FROM platform_compute_uploads u
  JOIN platform_compute_deployments d ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
  WHERE d.status IN ('failed','canceled','ready') AND u.received<u.parts
    AND NOT EXISTS (
        SELECT 1 FROM platform_compute_build_intents b
        WHERE (b.project_id,b.deployment_id)=(u.project_id,u.deployment_id) AND b.lease_until_ms>?2)
  ORDER BY u.created_at_ms LIMIT ?1)`;
const DEPLOYMENT_SWEEP = `DELETE FROM platform_compute_deployments WHERE rowid IN (
  SELECT d.rowid FROM platform_compute_deployments d
  WHERE d.status IN ('failed','canceled') AND d.created_at_ms<?1
    AND NOT EXISTS (
        SELECT 1 FROM platform_compute_resources r
        WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
          AND (r.active_deployment_id=d.id OR json_extract(r.document,'$.latestDeploymentId')=d.id))
    AND NOT EXISTS (
        SELECT 1 FROM platform_compute_build_intents b
        WHERE (b.project_id,b.deployment_id)=(d.project_id,d.id) AND b.lease_until_ms>?2)
  ORDER BY d.created_at_ms,d.id LIMIT ?3)`;
documented(UPLOAD_SWEEP);
documented(DEPLOYMENT_SWEEP);
assert.equal(run(UPLOAD_SWEEP, 100, NOW), 1, "only the failed deployment's incomplete upload is released");
assert.equal(present("platform_compute_uploads", "deployment_id='deployment-building'"), true);
assert.equal(present("platform_compute_uploads", "deployment_id='deployment-ready-file'"), true, "a complete upload is not a canceled upload");
assert.equal(present("platform_compute_uploads", "deployment_id='deployment-leased'"), true, "a leased build keeps its upload");
assert.equal(run(DEPLOYMENT_SWEEP, NOW - days(30), NOW, 100), 2);
assert.equal(present("platform_compute_deployments", "id='deployment-failed'"), false);
assert.equal(present("platform_compute_deployments", "id='deployment-ready-file'"), false);
assert.equal(present("platform_compute_deployments", "id='deployment-new'"), true);
assert.equal(present("platform_compute_deployments", "id='deployment-active'"), true, "the active deployment is kept");
assert.equal(present("platform_compute_deployments", "id='deployment-latest'"), true, "the latest deployment is kept");
assert.equal(present("platform_compute_deployments", "id='deployment-leased'"), true, "a leased build keeps its deployment");
assert.equal(present("platform_compute_deployments", "id='deployment-building'"), true, "a building deployment is not terminal");
pass("usage, site logs, executions, uploads and deployments: windows and live guards");

// The avatar and function-input families compare a key with a D1 pointer. The
// R2 list/delete half needs a bucket and is exercised by Miniflare, not here.
db.prepare("INSERT INTO platform_user_photos(project_id,user_id,photo_id,mime_type,size,updated_at) VALUES(?1,?2,'photo-live','image/png',1,?3)")
  .run(project, user, iso(NOW));
db.prepare("INSERT INTO platform_team_photos(project_id,team_id,photo_id,mime_type,size,updated_at) VALUES(?1,?2,'photo-team','image/png',1,?3)")
  .run(project, team, iso(NOW));
const avatarLive = (projectId, owner, photo, isTeam = false) =>
  projectId
    ? one(
        `SELECT 1 AS live FROM ${isTeam ? "platform_team_photos" : "platform_user_photos"}
         WHERE project_id=?1 AND ${isTeam ? "team_id" : "user_id"}=?2 AND photo_id=?3 LIMIT 1`,
        projectId,
        owner,
        photo,
      )
    : one(
        `SELECT 1 AS live FROM ${isTeam ? "platform_team_photos" : "platform_user_photos"}
         WHERE ${isTeam ? "team_id" : "user_id"}=?1 AND photo_id=?2 LIMIT 1`,
        owner,
        photo,
      );
assert.ok(avatarLive(project, user, "photo-live"));
assert.ok(avatarLive(project, team, "photo-team", true));
assert.equal(avatarLive(project, user, "photo-gone"), undefined);
assert.equal(avatarLive(null, user, "photo-gone"), undefined);
assert.ok(avatarLive(null, user, "photo-live"), "a legacy key is live while any project still has the photo row");

const inputLive = (projectId, executionId) =>
  one(
    `SELECT 1 AS live WHERE
       EXISTS (SELECT 1 FROM platform_function_input_gc WHERE project_id=?1 AND execution_id=?2)
       OR EXISTS (SELECT 1 FROM platform_function_jobs WHERE project_id=?1 AND execution_id=?2)`,
    projectId,
    executionId,
  );
assert.ok(inputLive(project, "execution-live"), "a GC row or job keeps the staged input");
assert.equal(inputLive(project, "execution-gone"), undefined);
assert.equal(inputLive(project, "execution-new"), undefined);
console.log(
  "pending R2: avatar and function-input object deletion needs the AVATARS/FUNCTIONS bindings; the D1 pointer decisions are proven above",
);
pass("orphaned object pointers: live photo, live input, missing pointers");

// ---------------------------------------------------------------------------
// 5. A project delete still cascades through the retention tables.
// ---------------------------------------------------------------------------
assert.doesNotThrow(() => run("DELETE FROM platform_projects WHERE id=?", project));
assert.equal(present("platform_sessions", "project_id=?", project), false);
assert.equal(present("platform_messaging_messages", "project_id=?", project), false);
assert.equal(present("platform_notifications", "project_id='console' AND target_project_id=?", project), true);
pass("project cascade completes; console notifications keep their dangling target until the short window");

// ---------------------------------------------------------------------------
// 6. Every migration index exists.
// ---------------------------------------------------------------------------
const indexes = db
  .prepare("SELECT name FROM sqlite_schema WHERE type='index' AND name LIKE 'platform_%' ORDER BY name")
  .all()
  .map((row) => row.name);
for (const name of [
  "platform_outbox_audit",
  "platform_messaging_messages_retention",
  "platform_schedules_message",
  "platform_notifications_retention",
  "platform_project_transfers_expiry",
  "platform_migrations_retention",
  "platform_auth_devices_anonymous",
]) {
  assert.ok(indexes.includes(name), `missing retention index ${name}`);
}
pass(`${migration} adds the 7 retention access paths`);

console.log(`retention-proof: ${passed.length} scenarios passed`);