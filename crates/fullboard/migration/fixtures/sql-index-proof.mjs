// SQL/index proof for `0142_sql_hot_path_indexes.sql`.
//
// Usage, from the repository root:
//
//   node crates/fullboard/migration/fixtures/sql-index-proof.mjs
//
// Replays every D1 migration into an in-memory SQLite database with
// `PRAGMA foreign_keys=ON` (the way D1 applies them), then:
//
//   * checks every index `0142` adds: table, columns, partial predicate, and
//     that no index already present in `0001`-`0141` has the same signature;
//   * runs `EXPLAIN QUERY PLAN` on each hot list route and each Cron sweep and
//     asserts the statement seeks an index (`SEARCH`) and performs no plain
//     table scan (`SCAN <table>` without `USING INDEX`);
//   * checks a record deletion's cascade statements reach records and
//     junctions by key, walking only the in-flight delete plan;
//   * seeds rows for two projects and checks the scoped statements return only
//     their own rows, in cursor order, and that the claim/delete statements
//     affect only the intended rows (row-count sanity).
//
// `FULLBOARD_MIGRATIONS_DIR` replays a different migration directory.
// `FULLBOARD_SQL_INDEX_SKIP` is a comma-separated list of files to skip; it
// exists so the proof can run while an unrelated migration is mid-authoring.
//
// Statements that still sort with `USE TEMP B-TREE` are expected: SQLite
// rejects `rowid` in an index expression, so the `coalesce(source_sequence,
// rowid)` cursor key used by records/files/users/tokens/memberships cannot be
// indexed. Those statements still seek the project prefix and never scan the
// table; the proof asserts exactly that and the audit records the sort.

import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");
const migration = "0142_sql_hot_path_indexes.sql";
const skip = new Set(
  (process.env.FULLBOARD_SQL_INDEX_SKIP ?? "")
    .split(",")
    .map((name) => name.trim())
    .filter(Boolean),
);
const migrationFiles = readdirSync(migrations)
  .filter((name) => name.endsWith(".sql") && !skip.has(name))
  .sort();
assert.ok(migrationFiles.includes(migration), `${migration} is missing from ${migrations}`);

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

function openDatabase(omit = []) {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  for (const name of migrationFiles) {
    if (omit.includes(name)) continue;
    try {
      db.exec(readFileSync(resolve(migrations, name), "utf8"));
    } catch (error) {
      throw new Error(`migration ${name} failed to apply: ${error.message}`);
    }
  }
  return db;
}

const explain = (db, sql, args = []) =>
  db
    .prepare(`EXPLAIN QUERY PLAN ${sql}`)
    .all(...args)
    .map((row) => String(row.detail));
const matches = (lines, pattern) => lines.some((line) => pattern.test(line));
const plainScans = (lines) => lines.filter((line) => /^SCAN [^ ]+$/.test(line));

const control = openDatabase([migration]);
const db = openDatabase();

// ---------------------------------------------------------------------------
// 1. Index shape, and no identical pre-existing access path.
// ---------------------------------------------------------------------------
const expectedIndexes = [
  {
    name: "platform_schema_jobs_collection",
    table: "platform_schema_jobs",
    columns: ["project_id", "database_id", "collection_id", "kind", "key", "action"],
    partial: false,
  },
  {
    name: "platform_sessions_user_created",
    table: "platform_sessions",
    columns: ["project_id", "user_id", "created_at_ms"],
    partial: false,
  },
  {
    name: "platform_migrations_claim",
    table: "platform_migrations",
    columns: ["status", "claim_until_ms", "sequence"],
    partial: false,
  },
  {
    name: "platform_monitor_alerts_updated",
    table: "platform_monitor_alerts",
    columns: ["updated_at"],
    partial: false,
  },
  {
    name: "platform_project_deletions_due",
    table: "platform_project_deletions",
    columns: ["updated_at"],
    partial: true,
  },
  {
    name: "platform_account_tokens_recovery",
    table: "platform_account_tokens",
    columns: ["delivery_attempt_at_ms"],
    partial: true,
  },
  {
    name: "platform_mfa_challenges_recovery",
    table: "platform_mfa_challenges",
    columns: ["delivery_attempt_at_ms"],
    partial: true,
  },
  {
    name: "platform_passkeys_unverified",
    table: "platform_passkeys",
    columns: ["created_at_ms"],
    partial: true,
  },
  {
    name: "platform_proxy_hostnames_lease",
    table: "platform_proxy_hostnames",
    columns: ["lease_until_ms"],
    partial: true,
  },
  {
    name: "platform_proxy_hostnames_delete",
    table: "platform_proxy_hostnames",
    columns: ["delete_requested", "provider_id"],
    partial: false,
  },
  {
    name: "platform_monitors_lookup",
    table: "platform_monitors",
    columns: ["id", "project_id"],
    partial: false,
  },
  {
    name: "platform_messaging_delivery_plans_ready",
    table: "platform_messaging_delivery_plans",
    columns: ["phase", "touched_at_ms", "project_id", "message_id"],
    partial: false,
  },
  {
    name: "platform_function_event_payloads_project",
    table: "platform_function_event_payloads",
    columns: ["project_id"],
    partial: false,
  },
  {
    name: "platform_record_operator_runs_project",
    table: "platform_record_operator_runs",
    columns: ["project_id"],
    partial: false,
  },
];

const indexList = (database, table) =>
  database.prepare("SELECT name, partial FROM pragma_index_list(?) ORDER BY name").all(table);
const indexColumns = (database, name) =>
  database.prepare("SELECT name FROM pragma_index_info(?) ORDER BY seqno").all(name).map((row) => row.name);

for (const expected of expectedIndexes) {
  const shape = indexList(db, expected.table).find((row) => row.name === expected.name);
  assert.ok(shape, `missing index ${expected.name}`);
  assert.deepEqual(indexColumns(db, expected.name), expected.columns, `${expected.name} columns`);
  assert.equal(shape.partial, Number(expected.partial), `${expected.name} partial flag`);

  const signature = `${expected.columns.join(",")}|${expected.partial ? 1 : 0}`;
  const duplicate = indexList(control, expected.table).find(
    (row) => `${indexColumns(control, row.name).join(",")}|${row.partial}` === signature,
  );
  assert.equal(duplicate, undefined, `${expected.name} duplicates the access path of ${duplicate?.name}`);
}
pass(`0142 adds ${expectedIndexes.length} access paths without an identical pre-existing index`);

// ---------------------------------------------------------------------------
// 2. Hot list routes: every page seeks an index and never scans the table.
// ---------------------------------------------------------------------------
const records = `SELECT response FROM (
    SELECT r.id AS cursor_key, r.response, r.mutation_token,
           r.source_sequence AS sequence, 1 AS eligible
    FROM platform_data_records r
    JOIN platform_collection_catalog c
      ON c.project_id = r.project_id AND c.database_id = r.database_id AND c.id = r.collection_id
    JOIN platform_database_catalog d
      ON d.project_id = r.project_id AND d.id = r.database_id
    WHERE r.project_id = 'p' AND r.database_id = 'd' AND r.collection_id = 'c'
      AND d.type IN ('legacy','tables') AND (1=1)
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const files = `SELECT response FROM (
    SELECT f.response, f.id AS cursor_key, coalesce(f.source_sequence, f.rowid) AS sequence, 1 AS eligible
    FROM platform_storage_files f
    JOIN platform_storage_buckets b
      ON b.project_id = f.project_id AND b.id = f.bucket_id AND b.generation = f.bucket_generation
    WHERE f.project_id = 'p' AND f.bucket_id = 'b' AND (f.state = 'ready' OR f.multipart = 1) AND (1=1)
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const users = `SELECT response FROM (
    SELECT u.id AS cursor_key, coalesce(u.source_sequence, u.rowid) AS sequence,
           u.rowid AS user_rowid, u.account_profile AS response, 1 AS eligible
    FROM platform_users u WHERE u.project_id = 'p' AND ('' = '' OR 1=1)
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const sessions = `SELECT s.id FROM platform_sessions s
    JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
    WHERE s.project_id = 'p' AND s.user_id = 'u1' AND (1=1)
    ORDER BY s.created_at_ms, s.rowid`;

const messages = `SELECT response FROM (
    SELECT id AS cursor_key, rowid AS message_rowid, sequence,
           json_object('$id',id,'createdAt',created_at,'status',status) AS response, 1 AS eligible
    FROM platform_messaging_messages WHERE project_id = 'p' AND (1=1)
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const deployments = `SELECT response FROM (
    SELECT d.id AS cursor_key,
           CASE WHEN d.source_sequence NOT GLOB '*[^0-9]*'
                THEN CAST(d.source_sequence AS INTEGER) ELSE d.rowid END AS sequence,
           1 AS eligible, d.document AS response
    FROM platform_compute_deployments d
    JOIN platform_compute_resources r ON
      (r.project_id,r.kind,r.id,r.source_sequence)
        = (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
    WHERE d.project_id = 'p' AND d.resource_kind = 'function' AND d.resource_id = 'f' AND (1=1)
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const siteLogs = `SELECT response FROM (
    SELECT l.id AS cursor_key, l.source_order AS sequence, l.response AS response, 1 AS eligible
    FROM platform_site_logs l
    JOIN platform_compute_resources p ON
      (p.project_id,p.kind,p.id,p.source_sequence)=(l.project_id,'site',l.site_id,l.site_sequence)
      AND p.enabled=1
    WHERE l.project_id = 'p' AND l.site_id = 's' AND l.site_sequence = '1' AND (1=1)
  ) WHERE eligible ORDER BY sequence DESC, cursor_key DESC LIMIT 25 OFFSET 0`;

const functionExecutions = `SELECT response FROM (
    SELECT l.id AS cursor_key, l.source_order AS sequence, l.response AS response, 1 AS eligible
    FROM platform_function_executions l
    JOIN platform_compute_resources p ON
      (p.project_id,p.kind,p.id,p.source_sequence)=(l.project_id,'function',l.function_id,l.function_sequence)
      AND p.enabled=1
    WHERE l.project_id = 'p' AND l.function_id = 'f' AND l.function_sequence = '1' AND (1=1)
  ) WHERE eligible ORDER BY sequence DESC, cursor_key DESC LIMIT 25 OFFSET 0`;

const notifications = `SELECT sequence,id FROM platform_notifications
    WHERE project_id = 'console' AND channel = 'console' AND resource_type = 'users'
      AND resource_id = 'u1' AND 1=1
    ORDER BY sequence ASC, id ASC LIMIT 25 OFFSET 0`;

const migrationsPage = `SELECT response, sequence FROM platform_migrations
    WHERE project_id = 'p' AND 1=1 ORDER BY sequence ASC, id ASC LIMIT 25 OFFSET 0`;

const webhooks = `SELECT id, sequence FROM platform_webhooks
    WHERE project_id = 'p' ORDER BY sequence`;

const monitors = `SELECT id, sequence FROM platform_monitors
    WHERE project_id = 'p' ORDER BY sequence ASC, id ASC LIMIT 25 OFFSET 0`;

const alerts = `SELECT id, sequence FROM platform_monitor_alerts
    WHERE project_id = 'p' ORDER BY sequence ASC, id ASC LIMIT 25 OFFSET 0`;

const fileTokens = `SELECT response FROM (
    SELECT id AS cursor_key, response AS response, coalesce(source_sequence, rowid) AS sequence, 1 AS eligible
    FROM platform_file_tokens
    WHERE project_id = 'p' AND bucket_id = 'b' AND file_id = 'f' AND object_key = 'k'
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const membershipsTeam = `SELECT response FROM (
    SELECT m.id AS cursor_key, coalesce(m.source_sequence, m.rowid) AS sequence,
           m.id AS response, 1 AS eligible
    FROM platform_memberships m
    JOIN platform_teams t ON (t.project_id, t.id) = (m.project_id, m.team_id)
    JOIN platform_users u ON (u.project_id, u.id) = (m.project_id, m.user_id)
    JOIN platform_projects p ON p.id = m.project_id
    WHERE m.project_id = 'p' AND 1=1 AND m.team_id = 't'
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const membershipsUser = `SELECT response FROM (
    SELECT m.id AS cursor_key, coalesce(m.source_sequence, m.rowid) AS sequence,
           m.id AS response, 1 AS eligible
    FROM platform_memberships m
    JOIN platform_teams t ON (t.project_id, t.id) = (m.project_id, m.team_id)
    JOIN platform_users u ON (u.project_id, u.id) = (m.project_id, m.user_id)
    JOIN platform_projects p ON p.id = m.project_id
    WHERE m.project_id = 'p' AND 1=1 AND m.user_id = 'u1'
  ) WHERE eligible ORDER BY sequence ASC, cursor_key ASC LIMIT 25 OFFSET 0`;

const listRoutes = [
  { name: "list.records", sql: records, table: "platform_data_records", index: /platform_record_order/ },
  { name: "list.files", sql: files, table: "platform_storage_files", index: /sqlite_autoindex_platform_storage_files_2/ },
  { name: "list.users", sql: users, table: "platform_users", index: /sqlite_autoindex_platform_users_1/ },
  { name: "list.sessions.account", sql: sessions, table: "platform_sessions", index: /platform_sessions_user_created/ },
  { name: "list.messages", sql: messages, table: "platform_messaging_messages", index: /sqlite_autoindex_platform_messaging_messages_\d/ },
  { name: "list.deployments", sql: deployments, table: "platform_compute_deployments", index: /platform_compute_deployments_by_resource/ },
  { name: "list.site_logs", sql: siteLogs, table: "platform_site_logs", index: /platform_site_logs_by_site/ },
  { name: "list.function_executions", sql: functionExecutions, table: "platform_function_executions", index: /platform_function_executions_by_function/ },
  { name: "list.notifications", sql: notifications, table: "platform_notifications", index: /platform_notifications_list/ },
  { name: "list.migrations", sql: migrationsPage, table: "platform_migrations", index: /sqlite_autoindex_platform_migrations_\d/ },
  { name: "list.webhooks", sql: webhooks, table: "platform_webhooks", index: /platform_webhooks_project_sequence/ },
  { name: "list.monitors", sql: monitors, table: "platform_monitors", index: /platform_monitors_order/ },
  { name: "list.alerts", sql: alerts, table: "platform_monitor_alerts", index: /platform_monitor_alerts_order/ },
  { name: "list.file_tokens", sql: fileTokens, table: "platform_file_tokens", index: /platform_file_tokens_by_object/ },
  { name: "list.memberships.team", sql: membershipsTeam, table: "platform_memberships", index: /platform_memberships_confirmed_team/ },
  { name: "list.memberships.user", sql: membershipsUser, table: "platform_memberships", index: /platform_memberships_by_user/ },
];

for (const route of listRoutes) {
  const plan = explain(db, route.sql);
  assert.ok(
    matches(plan, /^SEARCH .*USING (COVERING )?INDEX /) && matches(plan, route.index),
    `${route.name}: plan does not seek ${route.index}\n${plan.join("\n")}`,
  );
  assert.deepEqual(plainScans(plan), [], `${route.name}: table scan\n${plan.join("\n")}`);
}
pass(`the ${listRoutes.length} hot list routes seek an index with no table scan`);

// A record page walks `platform_record_order` in order: `source_sequence` is
// the sequence of every row (0205), so the page reads its rows and stops,
// instead of sorting the whole collection to keep 25.
{
  const plan = explain(db, records);
  assert.ok(matches(plan, /^SEARCH r USING INDEX platform_record_order /), `list.records: not ordered by platform_record_order\n${plan.join("\n")}`);
  assert.equal(plan.filter((line) => /TEMP B-TREE/.test(line)).length, 0, `list.records sorts the collection\n${plan.join("\n")}`);
}
pass("a record page is read in index order, without sorting the collection");

// The other families' pages, ordered by `coalesce(source_sequence, rowid)`, sort
// the rows of their prefix (not a table scan, but a cost that grows with the
// prefix). Prove the cursor sort cannot be indexed.
assert.throws(
  () => db.exec("CREATE INDEX probe_cursor ON platform_data_records (project_id, coalesce(source_sequence, rowid))"),
  /no such column: rowid/,
);
pass("coalesce(source_sequence, rowid) is not indexable, as documented");

// ---------------------------------------------------------------------------
// 3. Cleanup sweeps and worker claims.
// ---------------------------------------------------------------------------
const outboxDeletable = `SELECT o.id FROM platform_outbox o
    WHERE o.dispatched_at IS NOT NULL AND o.dispatched_at < '2026-01-01T00:00:00.000Z'
      AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id = o.id)
    ORDER BY o.dispatched_at, o.id LIMIT 500`;

const cancellations = `DELETE FROM platform_compute_uploads WHERE rowid IN (
    SELECT u.rowid FROM platform_compute_uploads u
    JOIN platform_compute_deployments d ON (d.project_id,d.id) = (u.project_id,u.deployment_id)
    WHERE d.status IN ('failed','canceled','ready') AND u.received < u.parts
    ORDER BY u.created_at_ms LIMIT 50)`;

const sweeps = [
  { name: "sweep.outbox.delivered", sql: outboxDeletable, table: "platform_outbox", index: /platform_outbox_delivered/ },
  {
    name: "sweep.outbox.delete",
    sql: `DELETE FROM platform_outbox WHERE id IN (${outboxDeletable})`,
    table: "platform_outbox",
    index: /platform_outbox_delivered/,
  },
  {
    name: "sweep.event_log",
    sql: `DELETE FROM platform_event_log WHERE outbox_id IN (${outboxDeletable})`,
    table: "platform_event_log",
    index: /INTEGER PRIMARY KEY/,
  },
  {
    name: "sweep.sessions",
    sql: `DELETE FROM platform_sessions WHERE rowid IN (
      SELECT rowid FROM platform_sessions
      WHERE expires_at_ms < CAST(unixepoch('subsec')*1000 AS INTEGER)
      ORDER BY expires_at_ms LIMIT 500)`,
    table: "platform_sessions",
    index: /platform_sessions_expiry/,
  },
  {
    name: "sweep.file_tokens",
    sql: `DELETE FROM platform_file_tokens WHERE rowid IN (
      SELECT rowid FROM platform_file_tokens
      WHERE expires_at_ms IS NOT NULL AND expires_at_ms < CAST(unixepoch('subsec')*1000 AS INTEGER)
      ORDER BY expires_at_ms LIMIT 500)`,
    table: "platform_file_tokens",
    index: /platform_file_tokens_expiry/,
  },
  {
    name: "sweep.refresh_nonces",
    sql: `DELETE FROM platform_session_refresh WHERE rowid IN (
      SELECT rowid FROM platform_session_refresh
      WHERE expires_at_ms < CAST(unixepoch('subsec')*1000 AS INTEGER)
      ORDER BY expires_at_ms LIMIT 500)`,
    table: "platform_session_refresh",
    index: /platform_session_refresh_expiry/,
  },
  {
    name: "sweep.transactions",
    sql: `DELETE FROM platform_transactions WHERE rowid IN (
      SELECT rowid FROM platform_transactions
      WHERE expires_at_ms <= CAST(unixepoch('subsec')*1000 AS INTEGER) - 60000
      ORDER BY expires_at_ms LIMIT 500)`,
    table: "platform_transactions",
    index: /platform_transactions_expiry/,
  },
  {
    name: "sweep.usage_events",
    sql: `DELETE FROM platform_usage_events WHERE rowid IN (
      SELECT rowid FROM platform_usage_events WHERE time_ms < 1900000000000
      ORDER BY time_ms LIMIT 2000)`,
    table: "platform_usage_events",
    index: /platform_usage_events_retention/,
  },
  {
    name: "sweep.delivery_plans",
    sql: `DELETE FROM platform_messaging_delivery_plans WHERE rowid IN (
      SELECT p.rowid FROM platform_messaging_delivery_plans p
      JOIN platform_messaging_messages m
        ON (m.project_id,m.id,m.sequence) = (p.project_id,p.message_id,p.message_sequence)
      WHERE p.phase IN ('ready','failed') AND m.status IN ('sent','failed')
        AND p.touched_at_ms < 1900000000000
      ORDER BY p.touched_at_ms LIMIT 500)`,
    table: "platform_messaging_delivery_plans",
    index: /(platform_messaging_delivery_plans_(retention|ready)|sqlite_autoindex_platform_messaging_delivery_plans_1)/,
  },
  {
    name: "sweep.deployments",
    sql: `SELECT d.project_id, d.id FROM platform_compute_deployments d
      LEFT JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id) = (d.project_id,d.id)
      LEFT JOIN platform_compute_build_intents b ON (b.project_id,b.deployment_id) = (d.project_id,d.id)
      WHERE d.status IN ('waiting','building') AND d.created_at_ms <= 1900000000000
        AND coalesce(d.build_started_at_ms,
              CAST(strftime('%s',json_extract(d.document,'$."$updatedAt"')) AS INTEGER)*1000,
              u.created_at_ms, d.created_at_ms) <= 1900000000000
        AND coalesce(b.lease_until_ms,0) <= 1900000000000
        AND NOT EXISTS (SELECT 1 FROM platform_compute_resources r
              WHERE (r.project_id,r.kind,r.id,r.source_sequence)
                = (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
                AND r.active_deployment_id = d.id)
      ORDER BY d.created_at_ms, d.id LIMIT 50`,
    table: "platform_compute_deployments",
    index: /platform_compute_deployments_cleanup/,
  },
  { name: "sweep.canceled_uploads", sql: cancellations, table: "platform_compute_uploads", index: /platform_compute_deployments_cleanup/ },
  {
    name: "sweep.webhook_delivered",
    sql: `DELETE FROM platform_webhook_deliveries
      WHERE status IN ('delivered','failed','skipped') AND created_at_ms < 1900000000000`,
    table: "platform_webhook_deliveries",
    index: /platform_webhook_deliveries_retention/,
  },
  {
    name: "sweep.webhook_pending",
    sql: `DELETE FROM platform_webhook_deliveries
      WHERE status IN ('pending','sending') AND created_at_ms < 1900000000000`,
    table: "platform_webhook_deliveries",
    index: /platform_webhook_deliveries_retention/,
  },
  {
    name: "sweep.list_cache",
    sql: `DELETE FROM platform_list_cache WHERE rowid IN (
      SELECT rowid FROM platform_list_cache WHERE expires_at_ms < 1900000000000)`,
    table: "platform_list_cache",
    index: /platform_list_cache_expiry/,
  },
  {
    name: "sweep.operator_runs",
    sql: `DELETE FROM platform_record_operator_runs WHERE rowid IN (
      SELECT rowid FROM platform_record_operator_runs WHERE expires_at_ms < 1900000000000)`,
    table: "platform_record_operator_runs",
    index: /platform_record_operator_expiry/,
  },
  {
    name: "sweep.presences",
    sql: `DELETE FROM platform_presences WHERE rowid IN (
      SELECT rowid FROM platform_presences WHERE expires_at_ms < 1900000000000)`,
    table: "platform_presences",
    index: /platform_presence_expiry/,
  },
  {
    name: "sweep.passkeys",
    sql: `DELETE FROM platform_passkeys WHERE rowid IN (
      SELECT rowid FROM platform_passkeys WHERE verified = 0 AND created_at_ms < 1900000000000
      ORDER BY created_at_ms LIMIT 500)`,
    table: "platform_passkeys",
    index: /platform_passkeys_unverified/,
  },
  {
    name: "sweep.account_token_recovery",
    sql: `UPDATE platform_account_tokens SET delivery_state='uncertain' WHERE rowid IN (
      SELECT rowid FROM platform_account_tokens
      WHERE delivery_state='sending' AND delivery_attempt_at_ms < 1900000000000 - 120000 LIMIT 500)`,
    table: "platform_account_tokens",
    index: /platform_account_tokens_recovery/,
  },
  {
    name: "sweep.mfa_recovery",
    sql: `UPDATE platform_mfa_challenges SET delivery_state='uncertain' WHERE rowid IN (
      SELECT rowid FROM platform_mfa_challenges
      WHERE delivery_state='sending' AND delivery_attempt_at_ms < 1900000000000 - 120000 LIMIT 500)`,
    table: "platform_mfa_challenges",
    index: /platform_mfa_challenges_recovery/,
  },
  {
    name: "sweep.hostname_lease",
    sql: `UPDATE platform_proxy_hostnames SET lease_id=NULL, lease_until_ms=0 WHERE rowid IN (
      SELECT rowid FROM platform_proxy_hostnames
      WHERE lease_id IS NOT NULL AND lease_until_ms <= 1900000000000
      ORDER BY lease_until_ms LIMIT 100)`,
    table: "platform_proxy_hostnames",
    index: /platform_proxy_hostnames_lease/,
  },
  {
    name: "sweep.hostname_delete_count",
    sql: `SELECT count(*) AS total FROM platform_proxy_hostnames
      WHERE delete_requested = 1 AND provider_id IS NOT NULL`,
    table: "platform_proxy_hostnames",
    index: /platform_proxy_hostnames_delete/,
  },
  {
    name: "sweep.project_deletions",
    sql: `SELECT project_id FROM platform_project_deletions
      WHERE stage <> 'done' ORDER BY updated_at LIMIT 10`,
    table: "platform_project_deletions",
    index: /platform_project_deletions_due/,
    // `stage <> 'done'` matches the whole partial index, so the planner walks
    // it in `updated_at` order instead of seeking one range. That is an
    // index-only ordered scan of unfinished jobs, not a table scan.
    mode: "index-scan",
  },
  {
    name: "worker.migrations_claim",
    sql: `UPDATE platform_migrations
      SET claim_token = 'claim', claim_until_ms = 2000, attempts = attempts + 1,
          status = 'processing',
          stage = CASE WHEN stage = 'init' OR claim_until_ms < 0 THEN 'processing' ELSE stage END,
          processed = iif(claim_until_ms < 0, 0, processed),
          total = iif(claim_until_ms < 0, 0, total),
          response = iif(claim_until_ms < 0,
              json_set(response, '$.status', 'pending', '$.stage', 'init',
                       '$.statusCounters', json('{}'), '$.resourceData', json('{}'),
                       '$.errors', json('[]'), '$."$updatedAt"', '2026-01-01T00:00:00.000+00:00'),
              response),
          updated_at = '2026-01-01T00:00:00.000+00:00'
      WHERE rowid = (
        SELECT rowid FROM platform_migrations
        WHERE status = 'pending' OR (status IN ('processing', 'failed') AND claim_until_ms < 0)
           OR (status = 'processing' AND claim_until_ms <= 1000)
        ORDER BY sequence LIMIT 1)
        AND (status = 'pending' OR (status IN ('processing', 'failed') AND claim_until_ms < 0)
             OR (status = 'processing' AND claim_until_ms <= 1000))`,
    table: "platform_migrations",
    index: /platform_migrations_claim/,
  },
  {
    name: "producer.alert_cursor",
    sql: `SELECT project_id, id, monitor_id, status, updated_at, rowid AS cursor_row
      FROM platform_monitor_alerts
      WHERE updated_at > '' OR (updated_at = '' AND rowid > 0)
      ORDER BY updated_at, rowid LIMIT 100`,
    table: "platform_monitor_alerts",
    index: /platform_monitor_alerts_updated/,
  },
  {
    name: "console.monitor_lookup",
    sql: `SELECT name, project_id, type FROM platform_monitors WHERE id = 'shared-monitor' LIMIT 1`,
    table: "platform_monitors",
    index: /platform_monitors_lookup/,
  },
  {
    name: "catalog.schema_job_delete",
    sql: `DELETE FROM platform_schema_jobs WHERE project_id = 'p' AND database_id = 'db1'`,
    table: "platform_schema_jobs",
    index: /platform_schema_jobs_collection/,
  },
  {
    name: "catalog.schema_job_lookup",
    sql: `SELECT 1 FROM platform_schema_jobs j
      WHERE j.project_id = 'p' AND j.database_id = 'db1' AND j.collection_id = 'c1'
        AND j.kind = 'index' AND j.key = 'k' AND j.action = 'create'`,
    table: "platform_schema_jobs",
    index: /platform_schema_jobs_collection/,
  },
  {
    name: "dispatch.ready_plans",
    sql: `SELECT p.project_id, p.message_id, CAST(p.message_sequence AS TEXT) AS message_sequence
      FROM platform_messaging_delivery_plans p
      JOIN platform_messaging_messages m
        ON (m.project_id,m.id,m.sequence) = (p.project_id,p.message_id,p.message_sequence)
      WHERE p.phase = 'ready' AND m.status = 'processing'
      ORDER BY p.touched_at_ms, p.project_id, p.message_id LIMIT 32`,
    table: "platform_messaging_delivery_plans",
    index: /platform_messaging_delivery_plans_ready/,
  },
  {
    // events.rs `publish_project`: claim a project's never-published events (0202).
    name: "events.publish_project",
    sql: `UPDATE platform_outbox SET published_at_ms = 2
      WHERE id IN (SELECT id FROM platform_outbox
                   WHERE project_id = 'p' AND dispatched_at IS NULL AND published_at_ms IS NULL
                   ORDER BY id LIMIT 100)`,
    table: "platform_outbox",
    index: /platform_outbox_project_pending/,
  },
  {
    // project_store.mjs `projectStorage`: one project's routing, once a minute per isolate (0203, 0204).
    name: "store.project_storage",
    sql: `SELECT p.storage,
            EXISTS (SELECT 1 FROM platform_store_migrations m
                    WHERE m.project_id = p.id AND m.state IN ('draining', 'copying', 'switching')) AS moving
          FROM platform_projects p WHERE p.id = 'p'`,
    table: "platform_projects",
    index: /sqlite_autoindex_platform_projects|PRIMARY KEY|INTEGER PRIMARY KEY|USING (COVERING )?INDEX/,
  },
  {
    // project_store.mjs `migrateStores`: the oldest unfinished move (0204).
    name: "store.migrations_open",
    sql: `SELECT * FROM platform_store_migrations WHERE state NOT IN ('done', 'failed') ORDER BY updated_at_ms LIMIT 1`,
    table: "platform_store_migrations",
    index: /platform_store_migrations_open/,
    mode: "index-scan",
  },
  {
    // events.rs `publish_pending`: the Cron recovery of unclaimed or stale claims.
    name: "events.publish_pending",
    sql: `UPDATE platform_outbox SET published_at_ms = 400000
      WHERE id IN (SELECT id FROM platform_outbox
                   WHERE dispatched_at IS NULL AND (published_at_ms IS NULL OR published_at_ms < 400000 - 300000)
                   ORDER BY id LIMIT 1000)`,
    table: "platform_outbox",
    index: /platform_outbox_pending/,
    mode: "index-scan",
  },
];

for (const sweep of sweeps) {
  const plan = explain(db, sweep.sql);
  const seeks = matches(plan, /^SEARCH .*USING (COVERING )?INDEX /) && matches(plan, sweep.index);
  const indexedScan =
    sweep.mode === "index-scan" && matches(plan, /^SCAN .*USING (COVERING )?INDEX /) && matches(plan, sweep.index);
  assert.ok(seeks || indexedScan, `${sweep.name}: plan does not use ${sweep.index}\n${plan.join("\n")}`);
  assert.deepEqual(plainScans(plan), [], `${sweep.name}: table scan\n${plan.join("\n")}`);
}
pass(`the ${sweeps.length} cleanup/claim statements seek an index with no table scan`);

// A record deletion's cascade statements (records/writes/cascade.rs) reach the
// records and junctions of its plan by key. They used a correlated EXISTS over
// the plan, which visited every record (and every junction) of every project
// for each deletion. The plan itself only holds the deletions in flight, so it
// is the one table these statements may walk.
const planDriven = [
  {
    name: "records.delete_descendants",
    sql: `DELETE FROM platform_data_records
          WHERE (project_id, database_id, collection_id, id) IN (
              SELECT p.project_id, p.database_id, p.collection_id, p.record_id
              FROM platform_record_delete_plan p
              WHERE p.depth>0 AND p.scope_id='c/r' AND p.operation_index=0)`,
    table: "platform_data_records",
  },
  {
    name: "records.delete_junctions",
    sql: `DELETE FROM platform_record_relations
          WHERE rowid IN (
              SELECT rel.rowid FROM platform_record_delete_plan p
              CROSS JOIN platform_record_relations rel
                ON rel.project_id=p.project_id AND rel.database_id=p.database_id
               AND rel.parent_collection_id=p.collection_id AND rel.parent_id=p.record_id
              WHERE p.scope_id='c/r' AND p.operation_index=0
              UNION
              SELECT rel.rowid FROM platform_record_delete_plan p
              CROSS JOIN platform_record_relations rel
                ON rel.project_id=p.project_id AND rel.database_id=p.database_id
               AND rel.child_collection_id=p.collection_id AND rel.child_id=p.record_id
              WHERE p.scope_id='c/r' AND p.operation_index=0)`,
    table: "platform_record_relations",
  },
];
for (const statement of planDriven) {
  const plan = explain(db, statement.sql);
  assert.ok(
    plan.some((line) => line.startsWith(`SEARCH ${statement.table} USING`)),
    `${statement.name}: ${statement.table} is not reached by key\n${plan.join("\n")}`,
  );
  assert.deepEqual(
    plan.filter((line) => /^SCAN /.test(line) && !/^SCAN p( |$)/.test(line)),
    [],
    `${statement.name}: a table other than the delete plan is scanned\n${plan.join("\n")}`,
  );
}
pass("a record deletion's cascade reaches its records and junctions by key");

// The project-delete cascade is the last resort after the deletion worker has
// drained the tenant. Every child it touches must seek its tenant key: the two
// children that used to scan are covered by 0142.
const cascade = explain(db, "DELETE FROM platform_projects WHERE id = 'p'");
assert.deepEqual(plainScans(cascade), [], `project-delete cascade scans a tenant table\n${cascade.join("\n")}`);
pass("the project-delete cascade seeks every tenant table");

// ---------------------------------------------------------------------------
// 4. Row-count sanity: two projects, scoped results, no cross-tenant bleed.
// ---------------------------------------------------------------------------
const stamp = "2026-01-01T00:00:00.000+00:00";
db.exec("BEGIN");
db.prepare("INSERT INTO platform_projects (id) VALUES (?)").run("p");
db.prepare("INSERT INTO platform_projects (id) VALUES (?)").run("q");

const user = db.prepare(
  "INSERT INTO platform_users (project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES (?,?,1,0,1,'{}')",
);
user.run("p", "u1");
user.run("p", "u2");
user.run("q", "u1");

const session = db.prepare(
  "INSERT INTO platform_sessions (project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) VALUES (?,?,?,?,?,?,1,'{}')",
);
for (const [project, owner, id, createdAt] of [
  ["p", "u1", "s1", 1],
  ["p", "u1", "s2", 2],
  ["p", "u1", "s3", 3],
  ["p", "u2", "s4", 1],
  ["p", "u2", "s5", 2],
  ["q", "u1", "s6", 1],
  ["q", "u1", "s7", 2],
]) {
  session.run(project, owner, id, id.padEnd(64, "0"), createdAt, 9_000_000_000_000);
}

const migrationRow = db.prepare(
  `INSERT INTO platform_migrations
     (project_id,id,sequence,status,stage,source,created_at,updated_at,idempotency_key,claim_until_ms,response)
   VALUES (?,?,?,?,?,?,?,?,?,?,?)`,
);
migrationRow.run("p", "m1", 1, "pending", "init", "Appwrite", stamp, stamp, "i1", 0, "{}");
migrationRow.run("p", "m2", 2, "processing", "processing", "Appwrite", stamp, stamp, "i2", 9_000_000_000_000, "{}");
migrationRow.run("p", "m3", 3, "completed", "done", "Appwrite", stamp, stamp, "i3", 0, "{}");
migrationRow.run("q", "m4", 1, "pending", "init", "Appwrite", stamp, stamp, "i4", 0, "{}");

const alert = db.prepare(
  `INSERT INTO platform_monitor_alerts
     (project_id,id,monitor_id,status,type,resource_type,resource_id,metric,rules,created_at,updated_at)
   VALUES (?,?,?,'firing','usage','function','f','', '[]',?,?)`,
);
alert.run("p", "a1", "mon1", stamp, "2026-01-01T00:00:10.000Z");
alert.run("p", "a2", "mon1", stamp, "2026-01-01T00:00:20.000Z");
alert.run("q", "a3", "mon2", stamp, "2026-01-01T00:00:15.000Z");

const monitor = db.prepare(
  `INSERT INTO platform_monitors
     (project_id,id,name,type,resource_type,resource_id,cooldown_seconds,created_at,updated_at)
   VALUES (?,?,?,'usage','function','f',300,?,?)`,
);
monitor.run("p", "shared-monitor", "Shared", stamp, stamp);
monitor.run("q", "other-monitor", "Other", stamp, stamp);

const database = db.prepare(
  "INSERT INTO platform_database_catalog (project_id,id,type,response) VALUES (?,?, 'legacy', '{}')",
);
for (const [project, id] of [["p", "db1"], ["p", "db2"], ["q", "db1"]]) {
  database.run(project, id);
  db.prepare(
    "INSERT INTO platform_collection_catalog (project_id,database_id,id,response) VALUES (?,?, 'c1', '{}')",
  ).run(project, id);
}

const schemaJob = db.prepare(
  `INSERT INTO platform_schema_jobs
     (id,project_id,database_id,collection_id,kind,key,action,tables,queued_at)
   VALUES (?,?,?,?,?,'k','create',0,?)`,
);
schemaJob.run("j1", "p", "db1", "c1", "index", stamp);
schemaJob.run("j2", "p", "db2", "c1", "index", stamp);
schemaJob.run("j3", "q", "db1", "c1", "index", stamp);

const deletion = db.prepare(
  "INSERT INTO platform_project_deletions (project_id,stage,created_at,updated_at) VALUES (?,?,?,?)",
);
deletion.run("p", "tenant", stamp, "2026-01-01T00:00:01.000Z");
deletion.run("q", "done", stamp, "2026-01-01T00:00:02.000Z");
deletion.run("z", "tenant", stamp, "2026-01-01T00:00:03.000Z");
db.exec("COMMIT");

assert.equal(db.prepare("SELECT count(*) AS total FROM platform_sessions").get().total, 7);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_migrations").get().total, 4);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts").get().total, 3);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitors").get().total, 2);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_schema_jobs").get().total, 3);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_project_deletions").get().total, 3);
pass("seeded row counts match the inserts");

const sessionRows = db.prepare(sessions).all();
assert.deepEqual(
  sessionRows.map((row) => row.id),
  ["s1", "s2", "s3"],
  "the session list returns only that user's sessions in cursor order",
);
assert.equal(
  db.prepare(sessions.replace("s.project_id = 'p'", "s.project_id = 'q'")).all().length,
  2,
  "the same user ID in another project returns only that project's sessions",
);

const claim = db
  .prepare(
    `UPDATE platform_migrations
       SET claim_token = 'claim', claim_until_ms = 2000, attempts = attempts + 1,
           status = 'processing',
           stage = CASE WHEN stage = 'init' THEN 'processing' ELSE stage END,
           updated_at = ?
       WHERE rowid = (
         SELECT rowid FROM platform_migrations
         WHERE status = 'pending' OR (status = 'processing' AND claim_until_ms <= ?)
         ORDER BY sequence LIMIT 1)
         AND (status = 'pending' OR (status = 'processing' AND claim_until_ms <= ?))
       RETURNING project_id, id`,
  )
  .all(stamp, 1000, 1000);
assert.deepEqual(claim.map((row) => `${row.project_id}/${row.id}`), ["p/m1"], "the claim picks the oldest open job");
pass("the migration claim affects exactly the oldest open job");

const produced = db
  .prepare(
    `SELECT id FROM platform_monitor_alerts
     WHERE updated_at > ? OR (updated_at = ? AND rowid > ?)
     ORDER BY updated_at, rowid LIMIT 100`,
  )
  .all("", "", 0);
assert.deepEqual(produced.map((row) => row.id), ["a1", "a3", "a2"], "the alert cursor spans projects in order");
pass("the alert producer cursor drains every project in (updated_at,rowid) order");

const deletedJobs = db.prepare("DELETE FROM platform_schema_jobs WHERE project_id = 'p' AND database_id = 'db1'").run();
assert.equal(deletedJobs.changes, 1, "the schema-job delete removed exactly one database's jobs");
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_schema_jobs").get().total, 2);
assert.equal(
  db.prepare("SELECT count(*) AS total FROM platform_schema_jobs WHERE project_id='q'").get().total,
  1,
  "the schema-job delete is project scoped",
);
pass("the schema-job delete removes only the targeted database");

const due = db
  .prepare("SELECT project_id FROM platform_project_deletions WHERE stage <> 'done' ORDER BY updated_at LIMIT 10")
  .all();
assert.deepEqual(due.map((row) => row.project_id), ["p", "z"], "finished deletions are not polled again");
pass("the deletion poll returns only unfinished jobs");

assert.equal(
  db.prepare("SELECT project_id FROM platform_monitors WHERE id = 'shared-monitor'").get().project_id,
  "p",
  "the console monitor lookup resolves across projects",
);
pass("the console monitor lookup resolves a monitor ID across projects");

assert.equal(db.prepare("PRAGMA integrity_check").get().integrity_check, "ok");
pass("PRAGMA integrity_check is ok");

console.log(`sql-index-proof: ${passed.length} scenarios passed`);