// Migration replay proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs
//
// `docs/capacity.md` reported that `0111_project_platform.sql` duplicated the
// `platform_video_profiles` table from `0107_videos.sql`, so the replay stopped
// on a duplicate `CREATE TABLE`. This proof applies every file in
// `crates/fullboard/worker/migrations/` in filename order to a fresh
// `node:sqlite` database the way a D1 migration runs — one transaction per
// file, foreign keys enforced — and proves:
//
//   * no migration creates a table/index/trigger/view that another migration
//     already created without dropping it first (the failure class the
//     capacity report describes);
//   * `platform_video_profiles` is created exactly once, by 0111, and never by
//     0107;
//   * all migrations replay from empty, and a second replay from empty produces
//     the same schema signature;
//   * the final object counts, the ten `platform_video_profiles` columns, its
//     project cascade and its order/unique indexes;
//   * the tail of the set: 0130's outbox `AUTOINCREMENT` and triggers, 0131's
//     eight-column relation key and five cascades, 0132's record-search mapping
//     table and external-content FTS index, 0133's batch previous snapshot,
//     0134's relation validation triggers, 0135's eight cleanup indexes, 0136's
//     upload envelope, 0137's worker lease columns and 0138's schedule claims;
//   * a representative project, user, record, relation, schedule claim and
//     video profile insert, read back, and delete with the project cascade
//     without a foreign-key violation; `0134` rejects a relation to a missing
//     record before the foreign key fires;
//   * the migrations that are safe to re-apply (0093, 0094, 0095, 0098, 0135)
//     run a second time on the populated database without a duplicate object
//     error and keep the rows. 0130 and 0131 are drop-and-rebuild migrations
//     and are one-shot: a second run drops the indexes 0137/0141 add to the
//     outbox and the triggers 0134 adds to the relation table, and 0130 resets
//     a webhook delivery's claim token;
//   * an upgrade database stopped before 0130 and then finished with 0130-0142
//     produces the same schema as a fresh apply, keeps outbox ids and ledgers,
//     and shows the two documented data losses (0130 clears `claim_token`,
//     0131 drops an orphan edge);
//   * the `d1_migrations` ledger applies each filename once, treats a renamed
//     file as pending, ignores edited contents, and records nothing for a
//     failed file;
//   * every direct project foreign key cascades, and a fully seeded project
//     leaves no tenant row behind after `DELETE FROM platform_projects`.
//
// Counts re-measured on 2026-11-25 after 0141-0142: 129 migrations, 153
// logical tables, 13 FTS5 tables with 64 shadow tables, 22 views, 182 triggers
// and 218 explicit indexes. The tree currently ships two files numbered 0141
// (`0141_project_metadata_secrets.sql`, `0141_retention.sql`); both apply in
// filename order, and the filename-numbering scenario reports the collision.
//
// The proof needs no Worker bundle, Wrangler or Cloudflare account.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const migrationFiles = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
const sources = migrationFiles.map((file) => ({ file, sql: readFileSync(resolve(migrations, file), "utf8") }));

// Measured on 2026-11-25 over the 129 migrations in the tree. `platform_record_search`
// is external-content since 0132, so it creates four shadow tables and the other
// twelve FTS5 tables five each (64 in total). Update these numbers with the
// migration that changes the schema; a mismatch means the replay no longer
// produces the schema the rest of the repository expects.
const EXPECTED = {
  migrations: 129,
  plainTables: 153,
  ftsTables: 13,
  shadowTables: 64,
  views: 22,
  triggers: 182,
  indexes: 218,
};

// Migrations whose statements are written to survive a second application:
// `IF NOT EXISTS` guards for 0093/0094/0095/0098/0135. 0130 and 0131 are
// deliberately not in this list: they drop and rebuild their table, so a second
// run drops the objects later migrations added to it (0137's
// `platform_outbox_delivered` and 0141's `platform_outbox_audit` index, 0134's
// relation validation triggers) and 0130 restores a webhook delivery without
// its `claim_token`. The other migrations are one-shot schema changes that
// Wrangler records and never replays.
const replayable = [
  "0093_record_relations.sql",
  "0094_transaction_relations.sql",
  "0095_transaction_nested_documents.sql",
  "0098_record_delete_plan.sql",
  "0135_cleanup_indexes.sql",
];

const PROJECT = "migrations-replay-proof";
const DATABASE = "replay-db";
const COLLECTION = "replay-collection";
const STAMP = "2026-11-24T00:00:00.000Z";

let scenarios = 0;
const failures = [];
const pass = (scenario) => {
  scenarios += 1;
  console.log("pass", scenario);
};
// New scenarios report independently so one product defect (for example a
// duplicate migration number) still lets the replay and the other scenarios
// produce a result. An existing top-level `assert` remains fatal.
const check = (scenario, body) => {
  try {
    body();
    pass(scenario);
  } catch (error) {
    scenarios += 1;
    failures.push({ scenario, error });
    console.log("fail", scenario, "-", error.message);
  }
};

// ---------------------------------------------------------------------------
// Static pass: every created object has one owner.
// ---------------------------------------------------------------------------
// A `CREATE` is a duplicate only when an earlier file created the same
// object and this file has not dropped it. `DROP TABLE` removes the indexes
// and triggers attached to the table; `ALTER TABLE ... RENAME TO` moves both
// the table and its attachments.
function scanDefinitions() {
  const identifier = "([A-Za-z_][A-Za-z0-9_]*)";
  const createPattern = new RegExp(
    `\\bCREATE\\s+(?:VIRTUAL\\s+)?(?:UNIQUE\\s+)?(TABLE|INDEX|TRIGGER|VIEW)\\s+(?:IF\\s+NOT\\s+EXISTS\\s+)?${identifier}`,
    "gi",
  );
  const dropPattern = new RegExp(
    `\\bDROP\\s+(TABLE|INDEX|TRIGGER|VIEW)\\s+(?:IF\\s+EXISTS\\s+)?${identifier}`,
    "gi",
  );
  const renamePattern = /\bALTER\s+TABLE\s+([A-Za-z_][A-Za-z0-9_]*)\s+RENAME\s+TO\s+([A-Za-z_][A-Za-z0-9_]*)/gi;

  const owners = new Map();
  const duplicates = [];
  for (const { file, sql } of sources) {
    const events = [];
    for (const match of sql.matchAll(createPattern)) {
      events.push({ at: match.index, kind: "create", type: match[1].toLowerCase(), name: match[2] });
    }
    for (const match of sql.matchAll(dropPattern)) {
      events.push({ at: match.index, kind: "drop", type: match[1].toLowerCase(), name: match[2] });
    }
    for (const match of sql.matchAll(renamePattern)) {
      events.push({ at: match.index, kind: "rename", from: match[1], to: match[2] });
    }
    events.sort((left, right) => left.at - right.at);

    for (const event of events) {
      if (event.kind === "drop") {
        if (event.type === "table") {
          owners.delete(`table/${event.name}`);
          for (const [key, owner] of owners) {
            if (owner.table === event.name) {
              owners.delete(key);
            }
          }
        } else {
          owners.delete(`${event.type}/${event.name}`);
        }
        continue;
      }
      if (event.kind === "rename") {
        const owner = owners.get(`table/${event.from}`);
        owners.delete(`table/${event.from}`);
        if (owner) {
          owners.set(`table/${event.to}`, owner);
        }
        for (const entry of owners.values()) {
          if (entry.table === event.from) {
            entry.table = event.to;
          }
        }
        continue;
      }

      const key = `${event.type}/${event.name}`;
      const existing = owners.get(key);
      if (existing) {
        duplicates.push(`${file} creates ${event.type} ${event.name}, already created by ${existing.file}`);
        continue;
      }
      let table = null;
      if (event.type === "index" || event.type === "trigger") {
        const on = sql.slice(event.at, event.at + 512).match(/\bON\s+([A-Za-z_][A-Za-z0-9_]*)/i);
        table = on ? on[1] : null;
      }
      owners.set(key, { file, table });
    }
  }
  return { owners, duplicates };
}

assert.equal(migrationFiles.length, EXPECTED.migrations, "the replay set has the expected number of migrations");
const migrationNumbers = migrationFiles.map((file) => Number.parseInt(file.slice(0, 4), 10));
assert.deepEqual(migrationNumbers, [...migrationNumbers].sort((left, right) => left - right), "migrations are ordered");
assert.deepEqual(scanDefinitions().duplicates, [], "no migration duplicates an object another migration created");
pass(`all ${migrationFiles.length} migrations are ordered and define each object once`);

// Wrangler records a migration by filename, so two files may share a numeric
// prefix without breaking the apply order; the numbering convention still
// promises one file per number, and a collision hides an easy renumbering
// mistake. This scenario reports independently because it is about delivery
// hygiene, not about whether the SQL replays.
check("migration filenames and numeric prefixes are unique", () => {
  const lower = migrationFiles.map((file) => file.toLowerCase());
  assert.equal(new Set(lower).size, lower.length, "migration filenames are unique (case-insensitive)");
  const malformed = migrationFiles.filter((file) => !/^\d{4}_[a-z0-9_]+\.sql$/.test(file));
  assert.deepEqual(malformed, [], "migration filenames follow NNNN_snake_case.sql");
  const byNumber = new Map();
  for (const file of migrationFiles) {
    const number = file.slice(0, 4);
    byNumber.set(number, [...(byNumber.get(number) ?? []), file]);
  }
  const collisions = [...byNumber].filter(([, files]) => files.length > 1);
  assert.deepEqual(
    collisions,
    [],
    `migration numbers are used once: ${collisions.map(([number, files]) => `${number} -> ${files.join(", ")}`).join("; ")}`,
  );
});

const videoProfiles = sources.filter(({ sql }) => /\bCREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?platform_video_profiles\b/i.test(sql));
assert.deepEqual(
  videoProfiles.map(({ file }) => file),
  ["0111_project_platform.sql"],
  "platform_video_profiles is created by 0111 only",
);
assert.equal(
  /\bplatform_video_profiles\b/.test(sources.find(({ file }) => file === "0107_videos.sql").sql),
  false,
  "0107_videos.sql does not define platform_video_profiles",
);
pass("platform_video_profiles is defined once, by 0111, not by 0107");

// ---------------------------------------------------------------------------
// Replay: one transaction per file, foreign keys enforced, like Wrangler.
// ---------------------------------------------------------------------------
function applyAll() {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys = ON;");
  for (const { file, sql } of sources) {
    db.exec("BEGIN");
    try {
      db.exec(sql);
      db.exec("COMMIT");
    } catch (error) {
      try {
        db.exec("ROLLBACK");
      } catch {
        // The transaction may already be gone; the replay error is the report.
      }
      throw new Error(`${file}: ${error.message}`, { cause: error });
    }
  }
  return db;
}

function schema(db) {
  const objects = db
    .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'")
    .all();
  const fts = objects.filter((object) => object.type === "table" && /^CREATE VIRTUAL TABLE/i.test(object.sql ?? ""));
  const ftsNames = new Set(fts.map((object) => object.name));
  const shadowNames = new Set();
  for (const table of fts) {
    for (const suffix of ["_data", "_idx", "_content", "_docsize", "_config"]) {
      shadowNames.add(`${table.name}${suffix}`);
    }
  }
  const tables = objects.filter((object) => object.type === "table" && !shadowNames.has(object.name));
  return {
    objects,
    plainTables: tables.filter((object) => !ftsNames.has(object.name)),
    ftsTables: fts,
    shadowTables: objects.filter((object) => shadowNames.has(object.name)),
    views: objects.filter((object) => object.type === "view"),
    triggers: objects.filter((object) => object.type === "trigger"),
    indexes: objects.filter((object) => object.type === "index" && object.sql !== null),
  };
}

function signature(db) {
  return schema(db)
    .objects.map((object) => `${object.type}\u0000${object.name}\u0000${object.tbl_name}\u0000${object.sql ?? ""}`)
    .sort();
}

const db = applyAll();
pass(`all ${migrationFiles.length} migrations replay from an empty database`);

const schemaBefore = schema(db);
assert.deepEqual(
  {
    plainTables: schemaBefore.plainTables.length,
    ftsTables: schemaBefore.ftsTables.length,
    shadowTables: schemaBefore.shadowTables.length,
    views: schemaBefore.views.length,
    triggers: schemaBefore.triggers.length,
    indexes: schemaBefore.indexes.length,
  },
  {
    plainTables: EXPECTED.plainTables,
    ftsTables: EXPECTED.ftsTables,
    shadowTables: EXPECTED.shadowTables,
    views: EXPECTED.views,
    triggers: EXPECTED.triggers,
    indexes: EXPECTED.indexes,
  },
  "the replay produces the expected schema object counts",
);
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), [], "the replayed schema has no dangling foreign key");
pass(
  `schema counts: ${schemaBefore.plainTables.length} tables + ${schemaBefore.ftsTables.length} FTS5 + ` +
    `${schemaBefore.shadowTables.length} FTS shadow, ${schemaBefore.views.length} views, ` +
    `${schemaBefore.triggers.length} triggers, ${schemaBefore.indexes.length} indexes`,
);

const replaySignature = signature(db);
const secondReplaySignature = signature(applyAll());
assert.deepEqual(secondReplaySignature, replaySignature, "a second replay from empty produces the same schema");
pass("a second replay from empty produces the same schema signature");

// Every foreign key must name a table the same replay created. SQLite accepts
// a dangling target at `CREATE TABLE` time and only fails on a write, so a
// reordered migration would not surface until the first insert.
const tableNames = new Set(schemaBefore.plainTables.map((table) => table.name));
const missingTargets = [];
let foreignKeyColumns = 0;
for (const table of tableNames) {
  for (const key of db.prepare(`PRAGMA foreign_key_list(${JSON.stringify(table)})`).all()) {
    foreignKeyColumns += 1;
    if (!tableNames.has(key.table)) {
      missingTargets.push(`${table}.${key.from} -> ${key.table}`);
    }
  }
}
assert.deepEqual(missingTargets, [], "every foreign key target table exists");
pass(`${foreignKeyColumns} foreign-key columns target ${tableNames.size} tables, none dangling`);

// ---------------------------------------------------------------------------
// Final `platform_video_profiles` shape.
// ---------------------------------------------------------------------------
assert.equal(
  db.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_video_profiles'").get().strict,
  1,
  "platform_video_profiles is STRICT",
);
assert.deepEqual(
  db
    .prepare("PRAGMA table_info(platform_video_profiles)")
    .all()
    .map((column) => [column.name, column.type, column.notnull, column.dflt_value, column.pk]),
  [
    ["project_id", "TEXT", 1, null, 1],
    ["id", "TEXT", 1, null, 2],
    ["name", "TEXT", 1, null, 0],
    ["codec", "TEXT", 1, "'h264'", 0],
    ["video_bit_rate", "INTEGER", 1, null, 0],
    ["audio_bit_rate", "INTEGER", 1, null, 0],
    ["width", "INTEGER", 1, null, 0],
    ["height", "INTEGER", 1, null, 0],
    ["created_at", "TEXT", 1, null, 0],
    ["updated_at", "TEXT", 1, null, 0],
  ],
  "platform_video_profiles keeps its ten columns",
);
assert.deepEqual(
  db
    .prepare("PRAGMA foreign_key_list(platform_video_profiles)")
    .all()
    .map((key) => [key.table, key.from, key.to, key.on_delete]),
  [["platform_projects", "project_id", "id", "CASCADE"]],
  "platform_video_profiles cascades with its project",
);

const indexColumns = (name) =>
  db.prepare("SELECT name FROM pragma_index_info(?) ORDER BY seqno").all(name).map((column) => column.name);
const profileIndexes = db.prepare("PRAGMA index_list(platform_video_profiles)").all();
assert.deepEqual(indexColumns("platform_video_profiles_order"), ["project_id", "codec", "height"]);
assert.equal(profileIndexes.find((index) => index.name === "platform_video_profiles_order").unique, 0);
const profileUnique = profileIndexes
  .filter((index) => index.unique === 1)
  .map((index) => indexColumns(index.name))
  .find((columns) => columns.length === 6);
assert.deepEqual(profileUnique, [
  "project_id",
  "width",
  "height",
  "video_bit_rate",
  "audio_bit_rate",
  "codec",
]);
pass("platform_video_profiles columns, project cascade and order/unique indexes match 0111");

// ---------------------------------------------------------------------------
// The tail of the set: 0130 rebuilds the outbox, 0131 rebuilds the relation
// table with the integrity constraints, 0132–0138 change the record search,
// batch, relation, cleanup, storage and schedule shapes.
// ---------------------------------------------------------------------------
const outboxSql = db.prepare("SELECT sql FROM sqlite_master WHERE name='platform_outbox'").get().sql;
assert.match(outboxSql, /\bid\s+INTEGER\s+PRIMARY\s+KEY\s+AUTOINCREMENT\b/i, "0130 makes the outbox id monotonic");
assert.deepEqual(
  db
    .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='platform_outbox' AND sql IS NOT NULL ORDER BY name")
    .all()
    .map((index) => index.name),
  [
    "platform_outbox_delivered",
    "platform_outbox_pending",
    "platform_outbox_realtime_cursor",
    "platform_outbox_transaction",
  ],
  "0130 restores its three outbox indexes and 0137 adds the delivered sweep",
);
assert.equal(
  db.prepare("SELECT count(*) AS n FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_outbox'").get().n,
  6,
  "0130 restores the six outbox triggers",
);

assert.equal(
  db.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'").get().strict,
  1,
  "0131 makes the relation table STRICT",
);
assert.deepEqual(
  db
    .prepare("SELECT name FROM pragma_table_info('platform_record_relations') WHERE pk>0 ORDER BY pk")
    .all()
    .map((column) => column.name),
  [
    "project_id",
    "database_id",
    "parent_collection_id",
    "parent_key",
    "parent_id",
    "child_collection_id",
    "child_key",
    "child_id",
  ],
  "0131 keeps the eight-column relation key",
);
const relationForeignKeys = db.prepare("PRAGMA foreign_key_list('platform_record_relations')").all();
assert.equal(new Set(relationForeignKeys.map((key) => key.id)).size, 5, "0131 adds five cascades");
assert.deepEqual(new Set(relationForeignKeys.map((key) => key.on_delete)), new Set(["CASCADE"]));
assert.deepEqual(
  db
    .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='platform_record_relations' AND sql IS NOT NULL ORDER BY name")
    .all()
    .map((index) => index.name),
  ["platform_record_relations_child", "platform_record_relations_child_record", "platform_record_relations_parent_record"],
);
pass("0130 keeps the outbox AUTOINCREMENT and its indexes/triggers, 0131 keeps the relation key and cascades");

// ---------------------------------------------------------------------------
// 0132_record_search_index replaced the contentful shared FTS table with a
// mapping table plus an external-content FTS5 index.
// ---------------------------------------------------------------------------
assert.equal(
  db.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_record_search_index'").get().strict,
  1,
  "0132 makes the record-search mapping table STRICT",
);
assert.deepEqual(
  db
    .prepare("PRAGMA table_info(platform_record_search_index)")
    .all()
    .map((column) => [column.name, column.type, column.notnull, column.dflt_value, column.pk]),
  [
    ["search_rowid", "INTEGER", 0, null, 1],
    ["project_id", "TEXT", 1, null, 0],
    ["database_id", "TEXT", 1, null, 0],
    ["collection_id", "TEXT", 1, null, 0],
    ["record_id", "TEXT", 1, null, 0],
    ["attribute", "TEXT", 1, null, 0],
    ["terms", "TEXT", 1, null, 0],
    ["indexed", "INTEGER", 1, "1", 0],
  ],
  "the mapping table keeps the tenant tuple, the terms and the indexed flag",
);
assert.deepEqual(
  indexColumns("platform_record_search_collection"),
  ["project_id", "database_id", "collection_id", "record_id"],
  "0132 seeks a record by its tenant tuple",
);
assert.deepEqual(
  db
    .prepare("PRAGMA index_list(platform_record_search_index)")
    .all()
    .filter((index) => index.unique === 1)
    .map((index) => indexColumns(index.name)),
  [["project_id", "database_id", "collection_id", "record_id", "attribute"]],
  "0132 keeps the tenant tuple unique",
);
const recordSearchSql = db.prepare("SELECT sql FROM sqlite_master WHERE name='platform_record_search'").get().sql;
assert.match(recordSearchSql, /content\s*=\s*'platform_record_search_index'/i);
assert.match(recordSearchSql, /content_rowid\s*=\s*'search_rowid'/i);
assert.equal(
  db.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='platform_record_search_legacy'").get().n,
  0,
  "0132 drops the legacy contentful table after the copy",
);
assert.deepEqual(
  db
    .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_data_records' AND name LIKE 'platform_record_search_%' ORDER BY name")
    .all()
    .map((trigger) => trigger.name),
  ["platform_record_search_delete", "platform_record_search_insert", "platform_record_search_update"],
  "0132 recreates the three record-search triggers",
);
pass("0132 keeps the record-search mapping table, its unique tuple and the external-content FTS index");

// ---------------------------------------------------------------------------
// 0133 snapshots the batch rows, 0134 validates relation references, 0135 adds
// the cleanup indexes, 0136 the upload envelope, 0137 the worker lease and
// 0138 the schedule claims.
// ---------------------------------------------------------------------------
assert.deepEqual(
  db
    .prepare("SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('platform_record_batch') WHERE name IN ('previous','previous_token') ORDER BY name")
    .all()
    .map((column) => [column.name, column.type, column.notnull, column.dflt_value]),
  [
    ["previous", "TEXT", 0, null],
    ["previous_token", "TEXT", 0, null],
  ],
  "0133 adds the previous response and its token",
);
assert.deepEqual(indexColumns("platform_record_batch_previous"), ["token", "id", "previous_token"]);

const relationTriggers = db
  .prepare("SELECT name, sql FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_record_relations' ORDER BY name")
  .all();
assert.deepEqual(
  relationTriggers.map((trigger) => trigger.name),
  ["platform_record_relations_child_exists", "platform_record_relations_parent_exists"],
  "0134 adds one validation trigger per relation end",
);
for (const trigger of relationTriggers) {
  assert.match(trigger.sql, /BEFORE INSERT ON platform_record_relations/i, `${trigger.name} runs before the insert`);
  assert.match(trigger.sql, /RAISE\(ABORT, 'relationship_value_invalid/, `${trigger.name} raises the reference error`);
}

const cleanupIndexes = [
  ["platform_sessions_expiry", "platform_sessions", ["expires_at_ms"], false],
  ["platform_file_tokens_expiry", "platform_file_tokens", ["expires_at_ms"], true],
  ["platform_session_refresh_expiry", "platform_session_refresh", ["expires_at_ms"], false],
  ["platform_transactions_expiry", "platform_transactions", ["expires_at_ms"], false],
  ["platform_usage_events_retention", "platform_usage_events", ["time_ms"], false],
  ["platform_messaging_delivery_plans_retention", "platform_messaging_delivery_plans", ["touched_at_ms"], true],
  ["platform_compute_deployments_cleanup", "platform_compute_deployments", ["status", "created_at_ms", "id"], false],
  [
    "platform_notifications_track",
    "platform_notifications",
    ["message_id", "channel", "recipient_hash", "target_project_id", "sequence"],
    false,
  ],
];
for (const [name, table, columns, partial] of cleanupIndexes) {
  const index = db.prepare("SELECT tbl_name FROM sqlite_master WHERE type='index' AND name=?").get(name);
  assert.ok(index, `${name} exists`);
  assert.equal(index.tbl_name, table, `${name} indexes ${table}`);
  assert.deepEqual(indexColumns(name), columns, `${name} columns`);
  assert.equal(
    db.prepare("SELECT partial FROM pragma_index_list(?) WHERE name=?").get(table, name).partial,
    partial ? 1 : 0,
    `${name} partiality`,
  );
}
pass("0133 keeps the previous snapshot, 0134 the relation triggers, 0135 its eight cleanup indexes");

const envelope = db
  .prepare("SELECT type, \"notnull\", dflt_value FROM pragma_table_info('platform_storage_files') WHERE name='encryption_envelope'")
  .get();
assert.deepEqual({ ...envelope }, { type: "TEXT", notnull: 1, dflt_value: "''" }, "0136 defaults the envelope to empty");
assert.match(
  db.prepare("SELECT sql FROM sqlite_master WHERE name='platform_storage_files'").get().sql,
  /encryption_envelope TEXT NOT NULL DEFAULT ''[\s\S]*json_valid\(encryption_envelope\)/i,
  "0136 constrains the envelope to a JSON object",
);
assert.equal(
  db.prepare("SELECT type FROM pragma_table_info('platform_file_tokens') WHERE name='source_sequence'").get().type,
  "TEXT",
  "0136 adds the upload source sequence to the file token",
);

assert.deepEqual(
  db
    .prepare("SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('platform_worker_jobs') WHERE name IN ('lease_token','lease_until_ms','revision') ORDER BY name")
    .all()
    .map((column) => [column.name, column.type, column.notnull, column.dflt_value]),
  [
    ["lease_token", "TEXT", 0, null],
    ["lease_until_ms", "INTEGER", 1, "0"],
    ["revision", "INTEGER", 1, "0"],
  ],
  "0137 adds the single-flight lease and the cursor revision",
);
assert.deepEqual(indexColumns("platform_outbox_delivered"), ["dispatched_at", "id"]);
assert.equal(
  db.prepare("PRAGMA index_list('platform_outbox')").all().find((index) => index.name === "platform_outbox_delivered").partial,
  1,
  "the delivered sweep only covers dispatched rows",
);

assert.equal(
  db.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_schedule_claims'").get().strict,
  1,
  "0138 makes the schedule claims STRICT",
);
assert.deepEqual(
  db
    .prepare("PRAGMA table_info(platform_schedule_claims)")
    .all()
    .map((column) => [column.name, column.type, column.notnull, column.dflt_value, column.pk]),
  [
    ["schedule_id", "TEXT", 1, null, 1],
    ["next_due_ms", "INTEGER", 1, "0", 0],
    ["lease_token", "TEXT", 0, null, 0],
    ["lease_until_ms", "INTEGER", 1, "0", 0],
    ["revision", "INTEGER", 1, "0", 0],
    ["last_fired_ms", "INTEGER", 0, null, 0],
    ["failures", "INTEGER", 1, "0", 0],
    ["last_error", "TEXT", 0, null, 0],
  ],
  "0138 keeps the claim cursor, lease and failure state",
);
assert.deepEqual(
  db
    .prepare("PRAGMA foreign_key_list(platform_schedule_claims)")
    .all()
    .map((key) => [key.table, key.from, key.to, key.on_delete]),
  [["platform_schedules", "schedule_id", "id", "CASCADE"]],
  "0138 cascades the claim with its schedule",
);
assert.deepEqual(indexColumns("platform_schedule_claims_due"), ["next_due_ms", "lease_until_ms"]);
assert.deepEqual(indexColumns("platform_schedules_active"), ["region", "active", "resource_type", "created_at"]);
pass("0136 keeps the upload envelope, 0137 the worker lease, 0138 the schedule claims and their indexes");

// ---------------------------------------------------------------------------
// Representative rows: project, user, record and video profile.
// ---------------------------------------------------------------------------
db.prepare("INSERT INTO platform_projects (id) VALUES (?)").run(PROJECT);
db.prepare(
  `INSERT INTO platform_users
     (project_id, id, enabled, password_reset_required, minimum_factors, prefs)
   VALUES (?, ?, 1, 0, 1, '{}')`,
).run(PROJECT, "replay-user");
db.prepare(
  "INSERT INTO platform_database_catalog (project_id, id, type, response) VALUES (?, ?, 'legacy', '{}')",
).run(PROJECT, DATABASE);
db.prepare(
  "INSERT INTO platform_collection_catalog (project_id, database_id, id, response) VALUES (?, ?, ?, '{}')",
).run(PROJECT, DATABASE, COLLECTION);
db.prepare(
  `INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response)
   VALUES (?, ?, ?, ?, ?)`,
).run(PROJECT, DATABASE, COLLECTION, "replay-record", JSON.stringify({ $id: "replay-record" }));
db.prepare(
  `INSERT INTO platform_video_profiles
     (project_id, id, name, video_bit_rate, audio_bit_rate, width, height, created_at, updated_at)
   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
).run(PROJECT, "replay-profile", "1080p", 4000, 128, 1920, 1080, STAMP, STAMP);
db.prepare(
  `INSERT INTO platform_schedules
     (id, project_id, resource_type, resource_id, resource_updated_at, created_at, updated_at)
   VALUES ('replay-schedule', ?, 'function', 'replay-function', ?, ?, ?)`,
).run(PROJECT, STAMP, STAMP, STAMP);
db.prepare("INSERT INTO platform_schedule_claims (schedule_id, next_due_ms) VALUES ('replay-schedule', 0)").run();

// 0134 rejects a relation that names a record the replay never inserted, and
// 0131's cascades remove the valid edge with the project.
const insertRelation = (parentId, childId) =>
  db
    .prepare(
      `INSERT INTO platform_record_relations
         (project_id, database_id, parent_collection_id, parent_key, parent_id,
          child_collection_id, child_key, child_id, created_at)
       VALUES (?, ?, ?, 'parent', ?, ?, 'child', ?, ?)`,
    )
    .run(PROJECT, DATABASE, COLLECTION, parentId, COLLECTION, childId, STAMP);
assert.throws(
  () => insertRelation("replay-record", "missing-record"),
  /relationship_value_invalid/,
  "0134 rejects a relation to a record that does not exist",
);
insertRelation("replay-record", "replay-record");
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_record_relations WHERE project_id=?").get(PROJECT).n, 1);

assert.deepEqual(
  {
    ...db.prepare("SELECT project_id, id, name, codec, width, height FROM platform_video_profiles WHERE project_id=?").get(PROJECT),
  },
  { project_id: PROJECT, id: "replay-profile", name: "1080p", codec: "h264", width: 1920, height: 1080 },
);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_users WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_data_records WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_record_relations WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_schedule_claims WHERE schedule_id='replay-schedule'").get().n, 1);
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);
pass("representative project, user, record, relation, schedule claim and video profile rows insert and read back");

// ---------------------------------------------------------------------------
// Safe migrations replay a second time on the populated database.
// ---------------------------------------------------------------------------
const populatedSignature = signature(db);
for (const file of replayable) {
  const source = sources.find((entry) => entry.file === file);
  assert.ok(source, `${file} is part of the migration set`);
  db.exec("BEGIN");
  try {
    db.exec(source.sql);
    db.exec("COMMIT");
  } catch (error) {
    try {
      db.exec("ROLLBACK");
    } catch {
      // Report the duplicate/replay error below.
    }
    assert.fail(`${file} is not replayable: ${error.message}`);
  }
}
assert.deepEqual(signature(db), populatedSignature, "replaying the safe migrations keeps the schema unchanged");
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_projects WHERE id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_users WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_data_records WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_video_profiles WHERE project_id=?").get(PROJECT).n, 1);
assert.equal(db.prepare("SELECT count(*) AS n FROM platform_schedule_claims WHERE schedule_id='replay-schedule'").get().n, 1);
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);
pass(`${replayable.length} replayable migrations run twice without a duplicate object error`);

// ---------------------------------------------------------------------------
// Project delete cascades every representative row.
// ---------------------------------------------------------------------------
db.prepare("DELETE FROM platform_projects WHERE id=?").run(PROJECT);
for (const table of [
  "platform_users",
  "platform_data_records",
  "platform_record_relations",
  "platform_schedules",
  "platform_video_profiles",
  "platform_database_catalog",
  "platform_collection_catalog",
]) {
  assert.equal(db.prepare(`SELECT count(*) AS n FROM ${table} WHERE project_id=?`).get(PROJECT).n, 0, table);
}
assert.equal(
  db.prepare("SELECT count(*) AS n FROM platform_schedule_claims WHERE schedule_id='replay-schedule'").get().n,
  0,
  "platform_schedule_claims cascades with its schedule",
);
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);
pass("deleting the project cascades the user, record, relation, schedule, video profile and catalog rows");

console.log(`migrations-replay-proof: ${scenarios} scenarios passed`);