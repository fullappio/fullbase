// Cleanup index proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/cleanup-indexes-proof.mjs
//
// Applies every D1 migration to an in-memory SQLite database (`node:sqlite`,
// foreign keys on the way D1 runs them) and proves
// `0135_cleanup_indexes.sql`:
//
//   * every index it adds has the expected table, columns and partial
//     predicate, and no identical access path existed before it;
//   * every scheduled cleanup statement that used to scan its table now has a
//     range seek, using the exact index the migration names;
//   * the outbox sweep keeps the worker-cron migration's index, the webhook
//     prune keeps the `0106_webhooks.sql` index and the event log keeps its
//     primary key, so 0132 does not repeat them;
//   * the cleanup statements still execute against a fresh schema;
//   * the `platform_worker_jobs` ledger still answers its name lookup from the
//     primary key (its unfiltered load is one row per task and is not a cleanup
//     scan);
//   * the migration-export sweep in `workers/deletes.rs::exports` is left as a
//     table scan because its predicate is an object-key prefix plus a JSON
//     timestamp, which a plain column index cannot serve. It is reported here
//     rather than hidden.
//
// Set `FULLBOARD_MIGRATIONS_DIR` to replay a different migration directory.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");
const migration = "0135_cleanup_indexes.sql";
const files = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
assert.ok(files.includes(migration), `${migration} is missing from ${migrations}`);

const NOW = 1_900_000_000_000;
const CUTOFF = "2026-01-01T00:00:00.000Z";

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

function openDatabase(names = files) {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  for (const name of names) {
    db.exec(readFileSync(resolve(migrations, name), "utf8"));
  }
  return db;
}

const explain = (db, sql, args) =>
  db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...args).map((row) => row.detail);
const matches = (lines, pattern) => lines.some((line) => pattern.test(line));

// The cleanup statements are copied from the Worker; each entry records the
// full scan the statement produced before 0132 and the access path after it.
const cleanups = [
  {
    name: "deletes.sessions",
    sql: `DELETE FROM platform_sessions WHERE rowid IN (
            SELECT rowid FROM platform_sessions
            WHERE expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
            ORDER BY expires_at_ms LIMIT ?1)`,
    args: [500],
    scan: /^SCAN platform_sessions$/,
    before: /^SCAN platform_sessions$/,
    after: /^SEARCH platform_sessions USING COVERING INDEX platform_sessions_expiry \(/,
  },
  {
    name: "deletes.file_tokens",
    sql: `DELETE FROM platform_file_tokens WHERE rowid IN (
            SELECT rowid FROM platform_file_tokens
            WHERE expires_at_ms IS NOT NULL
              AND expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
            ORDER BY expires_at_ms LIMIT ?1)`,
    args: [500],
    scan: /^SCAN platform_file_tokens$/,
    before: /^SCAN platform_file_tokens$/,
    after: /^SEARCH platform_file_tokens USING COVERING INDEX platform_file_tokens_expiry \(/,
  },
  {
    name: "maintenance.refresh_nonces",
    sql: `DELETE FROM platform_session_refresh WHERE rowid IN (
            SELECT rowid FROM platform_session_refresh
            WHERE expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
            ORDER BY expires_at_ms LIMIT ?1)`,
    args: [500],
    scan: /^SCAN platform_session_refresh$/,
    before: /^SCAN platform_session_refresh$/,
    after: /^SEARCH platform_session_refresh USING COVERING INDEX platform_session_refresh_expiry \(/,
  },
  {
    name: "database.transactions",
    sql: `DELETE FROM platform_transactions WHERE rowid IN (
            SELECT rowid FROM platform_transactions
            WHERE expires_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)-?1
            ORDER BY expires_at_ms LIMIT ?2)`,
    args: [60_000, 500],
    scan: /^SCAN platform_transactions$/,
    before: /^SCAN platform_transactions$/,
    after: /^SEARCH platform_transactions USING COVERING INDEX platform_transactions_expiry \(/,
  },
  {
    name: "maintenance.usage_events",
    sql: `DELETE FROM platform_usage_events WHERE rowid IN (
            SELECT rowid FROM platform_usage_events
            WHERE time_ms<?1 ORDER BY time_ms LIMIT ?2)`,
    args: [NOW, 2_000],
    scan: /^SCAN platform_usage_events$/,
    before: /^SCAN platform_usage_events USING COVERING INDEX platform_usage_events_window$/,
    after: /^SEARCH platform_usage_events USING COVERING INDEX platform_usage_events_retention \(/,
  },
  {
    name: "maintenance.delivery_plans",
    sql: `DELETE FROM platform_messaging_delivery_plans WHERE rowid IN (
            SELECT p.rowid FROM platform_messaging_delivery_plans p
            JOIN platform_messaging_messages m
              ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
            WHERE p.phase IN ('ready','failed') AND m.status IN ('sent','failed')
              AND p.touched_at_ms<?1
            ORDER BY p.touched_at_ms LIMIT ?2)`,
    args: [NOW, 500],
    scan: /^SCAN p$/,
    before: /^SCAN p$/,
    after: /^SEARCH p USING INDEX platform_messaging_delivery_plans_(retention|ready) \(/,
  },
  {
    name: "deletes.deployments",
    sql: `SELECT d.project_id,d.id,d.resource_kind,d.resource_id,d.source_sequence,d.document
           FROM platform_compute_deployments d
           LEFT JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
           LEFT JOIN platform_compute_build_intents b ON (b.project_id,b.deployment_id)=(d.project_id,d.id)
           WHERE d.status IN ('waiting','building')
             AND d.created_at_ms<=?1
             AND coalesce(
                   d.build_started_at_ms,
                   CAST(strftime('%s',json_extract(d.document,'$."$updatedAt"')) AS INTEGER)*1000,
                   u.created_at_ms,
                   d.created_at_ms
                 )<=?1
             AND coalesce(b.lease_until_ms,0)<=?2
             AND NOT EXISTS (
                 SELECT 1 FROM platform_compute_resources r
                 WHERE (r.project_id,r.kind,r.id,r.source_sequence)
                       =(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
                   AND r.active_deployment_id=d.id)
           ORDER BY d.created_at_ms,d.id LIMIT ?3`,
    args: [NOW, NOW, 50],
    scan: /^SCAN d$/,
    before: /^SCAN d$/,
    after: /^SEARCH d USING INDEX platform_compute_deployments_cleanup \(/,
  },
  {
    name: "deletes.canceled_uploads",
    sql: `DELETE FROM platform_compute_uploads WHERE rowid IN (
            SELECT u.rowid FROM platform_compute_uploads u
            JOIN platform_compute_deployments d ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
            WHERE d.status IN ('failed','canceled','ready') AND u.received<u.parts
            ORDER BY u.created_at_ms LIMIT ?1)`,
    args: [50],
    scan: /^SCAN u$/,
    before: /^SCAN u$/,
    after: /^SEARCH d USING INDEX platform_compute_deployments_cleanup \(/,
  },
  {
    name: "notifications.track",
    sql: `SELECT project_id,id,target_project_sequence FROM platform_notifications
           WHERE message_id=?1 AND channel=?2 AND recipient_hash=?3 AND target_project_id=?4
           ORDER BY sequence DESC LIMIT 1`,
    args: ["message", "console", "recipient", "project"],
    scan: /^SCAN platform_notifications$/,
    before: /^SCAN platform_notifications$/,
    after: /^SEARCH platform_notifications USING INDEX platform_notifications_track \(/,
  },
];

// ---------------------------------------------------------------------------
// 1. Index shape, and no identical pre-existing access path.
// ---------------------------------------------------------------------------
const expectedIndexes = [
  {
    name: "platform_sessions_expiry",
    table: "platform_sessions",
    columns: ["expires_at_ms"],
    partial: false,
    sql: /ON platform_sessions \(expires_at_ms\)$/,
  },
  {
    name: "platform_file_tokens_expiry",
    table: "platform_file_tokens",
    columns: ["expires_at_ms"],
    partial: true,
    sql: /ON platform_file_tokens \(expires_at_ms\) WHERE expires_at_ms IS NOT NULL$/,
  },
  {
    name: "platform_session_refresh_expiry",
    table: "platform_session_refresh",
    columns: ["expires_at_ms"],
    partial: false,
    sql: /ON platform_session_refresh \(expires_at_ms\)$/,
  },
  {
    name: "platform_transactions_expiry",
    table: "platform_transactions",
    columns: ["expires_at_ms"],
    partial: false,
    sql: /ON platform_transactions \(expires_at_ms\)$/,
  },
  {
    name: "platform_usage_events_retention",
    table: "platform_usage_events",
    columns: ["time_ms"],
    partial: false,
    sql: /ON platform_usage_events \(time_ms\)$/,
  },
  {
    name: "platform_messaging_delivery_plans_retention",
    table: "platform_messaging_delivery_plans",
    columns: ["touched_at_ms"],
    partial: true,
    sql: /ON platform_messaging_delivery_plans \(touched_at_ms\) WHERE phase IN \('ready', 'failed'\)$/,
  },
  {
    name: "platform_compute_deployments_cleanup",
    table: "platform_compute_deployments",
    columns: ["status", "created_at_ms", "id"],
    partial: false,
    sql: /ON platform_compute_deployments \(status, created_at_ms, id\)$/,
  },
  {
    name: "platform_notifications_track",
    table: "platform_notifications",
    columns: ["message_id", "channel", "recipient_hash", "target_project_id", "sequence"],
    partial: false,
    sql: /ON platform_notifications \(message_id, channel, recipient_hash, target_project_id, sequence\)$/,
  },
];

const indexList = (db, table) =>
  db.prepare("SELECT name, partial FROM pragma_index_list(?) ORDER BY name").all(table);
const indexColumns = (db, name) =>
  db.prepare("SELECT name FROM pragma_index_info(?) ORDER BY seqno").all(name).map((row) => row.name);
const indexSql = (db, name) => {
  const row = db.prepare("SELECT sql FROM sqlite_schema WHERE type='index' AND name=?").get(name);
  return row?.sql?.replace(/\s+/g, " ").trim();
};

const control = openDatabase(files.filter((name) => name < migration));
const db = openDatabase();

for (const expected of expectedIndexes) {
  const shape = indexList(db, expected.table).find((row) => row.name === expected.name);
  assert.ok(shape, `missing index ${expected.name}`);
  assert.deepEqual(indexColumns(db, expected.name), expected.columns, `${expected.name} columns`);
  assert.equal(shape.partial, Number(expected.partial), `${expected.name} partial flag`);
  assert.match(indexSql(db, expected.name) ?? "", expected.sql, `${expected.name} definition`);

  const signature = `${expected.columns.join(",")}|${expected.partial ? 1 : 0}`;
  const duplicate = indexList(control, expected.table).find(
    (row) => row.name !== expected.name && `${indexColumns(control, row.name).join(",")}|${row.partial}` === signature,
  );
  assert.equal(duplicate, undefined, `${expected.name} duplicates the access path of ${duplicate?.name}`);
}
pass("0132 adds 8 access paths without an identical pre-existing index");

// ---------------------------------------------------------------------------
// 2. Plans before and after the migration.
// ---------------------------------------------------------------------------
for (const cleanup of cleanups) {
  const before = explain(control, cleanup.sql, cleanup.args);
  const after = explain(db, cleanup.sql, cleanup.args);
  assert.ok(matches(before, cleanup.before), `${cleanup.name}: pre-0132 plan did not scan as expected\n${before.join("\n")}`);
  assert.ok(matches(after, cleanup.after), `${cleanup.name}: post-0132 plan did not use the expected index\n${after.join("\n")}`);
  assert.ok(!matches(after, cleanup.scan), `${cleanup.name}: post-0132 plan still scans the table\n${after.join("\n")}`);
}

// The delivery-plan statement joins the message row; the plan must still seek
// the plan table by the retention index and the message by its unique tuple.
const deliveryPlan = explain(db, cleanups.find((cleanup) => cleanup.name === "maintenance.delivery_plans").sql, [NOW, 500]);
assert.ok(
  matches(deliveryPlan, /^SEARCH m USING INDEX platform_messaging_message_instances \(project_id=\? AND id=\? AND sequence=\?\)$/),
  `delivery plan message join lost its index\n${deliveryPlan.join("\n")}`,
);
pass(`the 9 cleanup statements move from a table scan to the 0132 index`);

// ---------------------------------------------------------------------------
// 3. Access paths 0132 must not repeat.
// ---------------------------------------------------------------------------
const outboxSql = `DELETE FROM platform_outbox WHERE id IN (
    SELECT o.id FROM platform_outbox o
    WHERE o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
      AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
    ORDER BY o.id LIMIT ?2)`;
const outboxPlan = explain(db, outboxSql, [CUTOFF, 500]);
assert.ok(
  matches(outboxPlan, /^SEARCH o USING COVERING INDEX platform_outbox_delivered \(/),
  `the outbox sweep stopped using the outbox retention index\n${outboxPlan.join("\n")}`,
);
assert.ok(!matches(outboxPlan, /^SCAN o/), `the outbox sweep scans the journal\n${outboxPlan.join("\n")}`);

const eventLogSql = `DELETE FROM platform_event_log WHERE outbox_id IN (
    SELECT o.id FROM platform_outbox o
    WHERE o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
      AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
    ORDER BY o.id LIMIT ?2)`;
const eventLogPlan = explain(db, eventLogSql, [CUTOFF, 500]);
assert.ok(
  matches(eventLogPlan, /^SEARCH platform_event_log USING INTEGER PRIMARY KEY \(rowid=\?\)$/),
  `the event-log delete lost its primary-key seek\n${eventLogPlan.join("\n")}`,
);

for (const [name, sql] of [
  [
    "delivered",
    `DELETE FROM platform_webhook_deliveries
     WHERE status IN ('delivered', 'failed', 'skipped') AND created_at_ms < CAST(?1 AS INTEGER)`,
  ],
  [
    "pending",
    `DELETE FROM platform_webhook_deliveries
     WHERE status IN ('pending', 'sending') AND created_at_ms < CAST(?1 AS INTEGER)`,
  ],
]) {
  const plan = explain(db, sql, [String(NOW)]);
  assert.ok(
    matches(plan, /^SEARCH platform_webhook_deliveries USING COVERING INDEX platform_webhook_deliveries_retention \(status=\? AND created_at_ms<\?\)$/),
    `the ${name} webhook prune lost 0106's retention index\n${plan.join("\n")}`,
  );
}
assert.equal(
  indexList(db, "platform_webhook_deliveries").filter((row) => row.name === "platform_webhook_deliveries_retention").length,
  1,
  "0132 repeated the webhook retention index",
);
pass("outbox, event log and webhook prune keep their existing access paths");

// ---------------------------------------------------------------------------
// 4. The statements still run on a fresh schema.
// ---------------------------------------------------------------------------
for (const cleanup of cleanups) {
  assert.equal(db.prepare(cleanup.sql).run(...cleanup.args).changes, 0, `${cleanup.name} changed a row`);
}
assert.equal(db.prepare(outboxSql).run(CUTOFF, 500).changes, 0);
assert.equal(db.prepare(eventLogSql).run(CUTOFF, 500).changes, 0);
pass("every cleanup statement executes against the migrated schema");

// ---------------------------------------------------------------------------
// 5. Worker ledger: name lookups use the primary key, the unfiltered load is
//    one row per task, and there is no cleanup to index.
// ---------------------------------------------------------------------------
const ledgerLookup = explain(db, "SELECT cursor FROM platform_worker_jobs WHERE name=?1", ["deletes.sessions"]);
assert.ok(
  matches(ledgerLookup, /^SEARCH platform_worker_jobs USING INDEX sqlite_autoindex_platform_worker_jobs_1 \(name=\?\)$/),
  `the worker ledger name lookup lost its primary-key index\n${ledgerLookup.join("\n")}`,
);
const ledgerLoad = explain(db, "SELECT name,last_started_ms FROM platform_worker_jobs", []);
assert.ok(matches(ledgerLoad, /^SCAN platform_worker_jobs$/), "the worker ledger load changed shape");
pass("platform_worker_jobs keeps its primary-key lookup and one-row-per-task load");

// ---------------------------------------------------------------------------
// 6. Documented gap: the migration-export sweep still scans storage files.
// ---------------------------------------------------------------------------
const exportsSql = `DELETE FROM platform_storage_files WHERE rowid IN (
    SELECT rowid FROM platform_storage_files
    WHERE bucket_id='default' AND state='ready'
      AND substr(object_key,1,21)='fullboard/migrations/'
      AND julianday(json_extract(response,'$."$createdAt"'))<=julianday(?1)
    ORDER BY rowid LIMIT ?2)`;
const exportsPlan = explain(db, exportsSql, [CUTOFF, 50]);
assert.ok(
  matches(exportsPlan, /^SCAN platform_storage_files$/),
  `the export sweep unexpectedly gained an access path\n${exportsPlan.join("\n")}`,
);
console.log("note deletes.exports still scans platform_storage_files: the predicate is a substr(object_key) prefix plus a JSON timestamp");
console.log("note platform_notifications has no scheduled DELETE; 0132 only indexes the tracking lookup");

console.log(`cleanup-indexes-proof: ${passed.length} scenarios passed`);