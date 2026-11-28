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
//     and are one-shot: a second run drops the indexes 0137/0145 add to the
//     outbox and the triggers 0134 adds to the relation table, and 0130 resets
//     a webhook delivery's claim token;
//   * an upgrade database stopped before 0130 and then finished with 0130-0145
//     produces the same schema as a fresh apply, keeps outbox ids and ledgers,
//     and shows the two documented data losses (0130 clears `claim_token`,
//     0131 drops an orphan edge);
//   * the `d1_migrations` ledger applies each filename once, treats a renamed
//     file as pending, ignores edited contents, and records nothing for a
//     failed file;
//   * every direct project foreign key cascades, and a fully seeded project
//     leaves no tenant row behind after `DELETE FROM platform_projects`.
//
// Counts re-measured on 2026-11-25 after 0141-0145 (jobs events, hot-path
// indexes, account keys, project metadata secrets and retention): 131
// migrations, 155 logical tables, 13 FTS5 tables with 64 shadow tables, 22
// views, 183 triggers and 225 explicit indexes. The filename scenarios assert
// one file per number and one file per name.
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

// Measured on 2026-11-25 over the 131 migrations in the tree; 0201 (2026-11-26)
// redefines one view and adds no object, so only the file count moved; 0202
// (2026-11-27) adds a column and the `platform_outbox_project_pending` index; 0203
// (2026-11-28) the `storage` column and its partial index; 0204 the store
// migration ledger and its two partial indexes. `platform_record_search`
// is external-content since 0132, so it creates four shadow tables and the other
// twelve FTS5 tables five each (64 in total). Update these numbers with the
// migration that changes the schema; a mismatch means the replay no longer
// produces the schema the rest of the repository expects.
// A project store applies the same files from `worker/store_migrations.mjs`;
// a file missing there would leave stores on an older schema than D1.
{
  const listed = [...readFileSync(resolve(migrations, "../store_migrations.mjs"), "utf8").matchAll(/\{ name: "([^"]+)"/g)].map((m) => m[1]);
  if (JSON.stringify(listed) !== JSON.stringify(migrationFiles)) {
    throw new Error(`store_migrations.mjs lists ${listed.length} files, migrations/ has ${migrationFiles.length}; regenerate it`);
  }
}

const EXPECTED = {
  migrations: 135,
  plainTables: 156,
  ftsTables: 13,
  shadowTables: 64,
  views: 22,
  triggers: 183,
  indexes: 228,
};

// Migrations whose statements are written to survive a second application:
// `IF NOT EXISTS` guards for 0093/0094/0095/0098/0135. 0130 and 0131 are
// deliberately not in this list: they drop and rebuild their table, so a second
// run drops the objects later migrations added to it (0137's
// `platform_outbox_delivered` and 0145_retention's `platform_outbox_audit`
// index, 0202's `platform_outbox_project_pending`, 0134's relation validation
// triggers) and 0130 restores a webhook
// delivery without its `claim_token`. The other migrations are one-shot schema
// changes that Wrangler records and never replays.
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

// Seeds shared by the upgrade-path and re-apply scenarios. The helpers assume
// the project row and the schema it targets already exist.
function insertProject(database, project) {
  database.prepare("INSERT INTO platform_projects (id) VALUES (?)").run(project);
}

function seedOutboxLedger(database, project, { claimToken = "" } = {}) {
  database.prepare(
    `INSERT INTO platform_users
       (project_id, id, enabled, password_reset_required, minimum_factors, prefs)
     VALUES (?, 'seed-user', 1, 0, 1, '{}')`,
  ).run(project);
  database.prepare(
    `INSERT INTO platform_webhooks
       (project_id, id, sequence, name, url, events, secret, created_at, created_at_ms, updated_at)
     VALUES (?, 'seed-webhook', 1, 'seed webhook', 'https://example.test/hook', '[]', 'secret', ?, 1, ?)`,
  ).run(project, STAMP, STAMP);
  const outboxId = Number(
    database
      .prepare(
        `INSERT INTO platform_outbox
           (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         VALUES (?, 'seed-user', 'users.seed-user.update', 'user.update', 'user/seed-user', '{}', ?)`,
      )
      .run(project, STAMP).lastInsertRowid,
  );
  database
    .prepare("INSERT INTO platform_event_log (outbox_id, received_at) VALUES (?, ?)")
    .run(outboxId, STAMP);
  database
    .prepare(
      `INSERT INTO platform_realtime_acl (outbox_id, parent_acl, child_security, resource_version)
       VALUES (?, '[]', 0, '1')`,
    )
    .run(outboxId);
  database
    .prepare(
      `INSERT INTO platform_function_event_payloads (outbox_id, project_id, name, body)
       VALUES (?, ?, 'users.seed-user.update', '{}')`,
    )
    .run(outboxId, project);
  database
    .prepare(
      `INSERT INTO platform_webhook_deliveries
         (project_id, webhook_id, outbox_id, event, payload, actor_id, status, attempts, claim_token,
          next_attempt_at_ms, created_at_ms)
       VALUES (?, 'seed-webhook', ?, 'users.seed-user.update', '{}', 'seed-user', 'sending', 0, ?, 1, 1)`,
    )
    .run(project, outboxId, claimToken);
  return { outboxId };
}

function seedRecordGraph(database, project) {
  database
    .prepare("INSERT INTO platform_database_catalog (project_id, id, type, response) VALUES (?, 'seed-db', 'legacy', '{}')")
    .run(project);
  database
    .prepare("INSERT INTO platform_collection_catalog (project_id, database_id, id, response) VALUES (?, 'seed-db', 'seed-collection', '{}')")
    .run(project);
  for (const id of ["seed-record", "seed-child"]) {
    database
      .prepare(
        `INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response)
         VALUES (?, 'seed-db', 'seed-collection', ?, ?)`,
      )
      .run(project, id, JSON.stringify({ $id: id }));
  }
}

function seedRelation(database, project, parentId, childId) {
  return database
    .prepare(
      `INSERT INTO platform_record_relations
         (project_id, database_id, parent_collection_id, parent_key, parent_id,
          child_collection_id, child_key, child_id, created_at)
       VALUES (?, 'seed-db', 'seed-collection', 'parent', ?, 'seed-collection', 'child', ?, ?)`,
    )
    .run(project, parentId, childId, STAMP);
}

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
// mistake. These scenarios report independently because they are about
// delivery hygiene, not about whether the SQL replays.
check("migration filenames are unique and well-formed", () => {
  const lower = migrationFiles.map((file) => file.toLowerCase());
  assert.equal(new Set(lower).size, lower.length, "migration filenames are unique (case-insensitive)");
  const malformed = migrationFiles.filter((file) => !/^\d{4}_[a-z0-9_]+\.sql$/.test(file));
  assert.deepEqual(malformed, [], "migration filenames follow NNNN_snake_case.sql");
});

check("migration numeric prefixes are used once", () => {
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
function applyFile(database, file, sql) {
  database.exec("BEGIN");
  try {
    database.exec(sql);
    database.exec("COMMIT");
  } catch (error) {
    try {
      database.exec("ROLLBACK");
    } catch {
      // The transaction may already be gone; the replay error is the report.
    }
    throw new Error(`${file}: ${error.message}`, { cause: error });
  }
}

function applyFiles(list, database = new DatabaseSync(":memory:")) {
  database.exec("PRAGMA foreign_keys = ON;");
  for (const { file, sql } of list) {
    applyFile(database, file, sql);
  }
  return database;
}

function applyAll() {
  return applyFiles(sources);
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

function counts(database) {
  const current = schema(database);
  return {
    plainTables: current.plainTables.length,
    ftsTables: current.ftsTables.length,
    shadowTables: current.shadowTables.length,
    views: current.views.length,
    triggers: current.triggers.length,
    indexes: current.indexes.length,
  };
}

// `signature` rows are `type\0name\0table\0sql`; a delta names the object only,
// so a re-applied migration reports `index platform_outbox_delivered` rather
// than an unreadable SQL diff.
function schemaDelta(before, after) {
  const keys = (rows) => rows.map((row) => row.split("\u0000").slice(0, 2).join(" "));
  const beforeKeys = new Set(keys(before));
  const afterKeys = new Set(keys(after));
  return {
    removed: keys(before).filter((key) => !afterKeys.has(key)),
    added: keys(after).filter((key) => !beforeKeys.has(key)),
  };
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

check("the full apply passes PRAGMA integrity_check", () => {
  assert.deepEqual(
    db.prepare("PRAGMA integrity_check").all().map((row) => row.integrity_check),
    ["ok"],
    "integrity_check reports ok",
  );
  assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), [], "foreign_key_check reports no violation");
});

const replaySignature = signature(db);
const secondReplaySignature = signature(applyAll());
assert.deepEqual(secondReplaySignature, replaySignature, "a second replay from empty produces the same schema");
pass("a second replay from empty produces the same schema signature");

// ---------------------------------------------------------------------------
// Wrangler's ledger. `d1_migrations` stores the filename after the file
// commits; the schema is the same shape used by
// `fixtures/backup-local-roundtrip.sh`. A second run skips every recorded
// name, an edited file is invisible because no hash is stored, a renamed file
// is a new name that runs again, and a failed file records nothing.
// ---------------------------------------------------------------------------
check("d1_migrations applies each filename once and records only committed files", () => {
  const ledger = new DatabaseSync(":memory:");
  ledger.exec(
    `CREATE TABLE d1_migrations (
       id INTEGER PRIMARY KEY AUTOINCREMENT,
       name TEXT UNIQUE,
       applied_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
     );`,
  );
  ledger.exec("PRAGMA foreign_keys = ON;");

  let applied = [];
  const migrate = (list) => {
    const done = new Set(ledger.prepare("SELECT name FROM d1_migrations").all().map((row) => row.name));
    for (const { file, sql } of list) {
      if (done.has(file)) {
        continue;
      }
      ledger.exec("BEGIN");
      try {
        ledger.exec(sql);
        ledger.prepare("INSERT INTO d1_migrations (name) VALUES (?)").run(file);
        ledger.exec("COMMIT");
        applied.push(file);
      } catch (error) {
        try {
          ledger.exec("ROLLBACK");
        } catch {
          // The failed statement is the report.
        }
        throw new Error(`${file}: ${error.message}`, { cause: error });
      }
    }
  };

  migrate(sources);
  assert.deepEqual(applied, migrationFiles, "the first pass applies every file in filename order");
  const appliedRows = ledger.prepare("SELECT id, name, applied_at FROM d1_migrations ORDER BY id").all();
  assert.deepEqual(appliedRows.map((row) => row.name), migrationFiles, "the ledger stores the filename");
  assert.deepEqual(
    appliedRows.map((row) => row.id),
    migrationFiles.map((_, index) => index + 1),
    "the ledger id follows the apply order",
  );
  assert.ok(
    appliedRows.every((row) => typeof row.applied_at === "string" && row.applied_at.length > 0),
    "applied_at is recorded for every file",
  );

  applied = [];
  migrate(sources);
  assert.deepEqual(applied, [], "a second pass applies nothing");

  // M-05: only the name is stored, so editing an applied file does not re-run
  // it. The prefix is a comment so this proves the ledger, not a second SQL
  // parse of the changed file.
  applied = [];
  migrate(sources.map((entry, index) => (index === 0 ? { ...entry, sql: `-- edited after apply\n${entry.sql}` } : entry)));
  assert.deepEqual(applied, [], "edited contents under a recorded filename are not re-applied");

  // Renaming an applied file makes the ledger see a new migration. Applying the
  // renamed 0001 again collides with the objects the recorded 0001 created.
  applied = [];
  assert.throws(
    () =>
      migrate(
        sources.map((entry, index) => (index === 0 ? { ...entry, file: "0001_platform_renamed.sql" } : entry)),
      ),
    /0001_platform_renamed\.sql: .*already exists/,
    "a renamed applied file re-runs and fails on the existing schema",
  );
  assert.equal(
    ledger.prepare("SELECT count(*) AS n FROM d1_migrations").get().n,
    migrationFiles.length,
    "a failed rename adds no ledger row",
  );

  // A failed file rolls back and is not recorded; the previous rows stay.
  assert.throws(
    () => migrate([{ file: "9999_broken.sql", sql: "CREATE TABLE broken (" }]),
    /9999_broken\.sql:/,
    "a failed migration is reported with its filename",
  );
  assert.equal(
    ledger.prepare("SELECT count(*) AS n FROM d1_migrations").get().n,
    migrationFiles.length,
    "a failed file adds no ledger row",
  );
  assert.equal(
    ledger.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='broken'").get().n,
    0,
    "a failed file rolls its statement back",
  );

  // The ledger belongs to D1, not to the application schema.
  assert.equal(
    db.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='d1_migrations'").get().n,
    0,
    "the replay does not create d1_migrations",
  );
});

// ---------------------------------------------------------------------------
// Upgrade path. A database that stopped before 0130 (the local `.wrangler`
// ledger is at 0099) applies every file before 0130, holds tenant data, and
// then receives 0130-0145. The tail must land on the same schema as a fresh
// apply and keep the outbox high-water mark; the two known data losses are
// asserted.
// ---------------------------------------------------------------------------
const preOutbox = sources.filter(({ file }) => file < "0130_outbox_autoincrement.sql");
const fromOutbox = sources.filter(({ file }) => file >= "0130_outbox_autoincrement.sql");

check("upgrade from the pre-0130 schema matches a fresh apply and keeps outbox ids", () => {
  const upgrade = new DatabaseSync(":memory:");
  upgrade.exec("PRAGMA foreign_keys = ON;");
  applyFiles(preOutbox, upgrade);

  assert.doesNotMatch(
    upgrade.prepare("SELECT sql FROM sqlite_master WHERE name='platform_outbox'").get().sql,
    /AUTOINCREMENT/i,
    "the pre-0130 outbox is a rowid alias without AUTOINCREMENT",
  );
  assert.equal(
    upgrade.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'").get().strict,
    0,
    "0093's relation table is not STRICT",
  );
  assert.deepEqual(
    upgrade.prepare("PRAGMA foreign_key_list('platform_record_relations')").all(),
    [],
    "0093's relation table has no foreign keys",
  );

  insertProject(upgrade, "upgrade-project");
  const { outboxId } = seedOutboxLedger(upgrade, "upgrade-project", { claimToken: "worker-claim" });
  assert.equal(outboxId, 1, "the pre-0130 outbox starts at id 1");
  seedRecordGraph(upgrade, "upgrade-project");
  seedRelation(upgrade, "upgrade-project", "seed-record", "seed-child");
  seedRelation(upgrade, "upgrade-project", "seed-record", "missing-child");

  applyFiles(fromOutbox, upgrade);

  assert.deepEqual(
    upgrade.prepare("SELECT id, event FROM platform_outbox ORDER BY id").all().map((row) => ({ ...row })),
    [{ id: 1, event: "users.seed-user.update" }],
    "0130 copies the outbox row with its id",
  );
  assert.equal(
    upgrade.prepare("SELECT seq FROM sqlite_sequence WHERE name='platform_outbox'").get().seq,
    1,
    "0130 seeds the AUTOINCREMENT high-water mark",
  );
  for (const table of [
    "platform_event_log",
    "platform_realtime_acl",
    "platform_function_event_origins",
    "platform_function_event_payloads",
  ]) {
    assert.equal(upgrade.prepare(`SELECT count(*) AS n FROM ${table}`).get().n, 1, `${table} is restored`);
  }
  assert.deepEqual(
    { ...upgrade.prepare("SELECT outbox_id, status, claim_token FROM platform_webhook_deliveries").get() },
    { outbox_id: 1, status: "sending", claim_token: "" },
    "0130 restores the in-flight delivery without claim_token (M-04)",
  );
  assert.deepEqual(
    upgrade
      .prepare("SELECT parent_id, child_id FROM platform_record_relations ORDER BY parent_id, child_id")
      .all()
      .map((row) => ({ ...row })),
    [{ parent_id: "seed-record", child_id: "seed-child" }],
    "0131 keeps the valid edge and silently drops the orphan (M-10)",
  );
  assert.equal(
    upgrade.prepare("SELECT count(*) AS n FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_record_relations'").get().n,
    2,
    "the tail applies 0134's two relation validation triggers",
  );

  assert.deepEqual(signature(upgrade), replaySignature, "the upgrade path produces the fresh-apply schema");
  assert.deepEqual(
    counts(upgrade),
    {
      plainTables: EXPECTED.plainTables,
      ftsTables: EXPECTED.ftsTables,
      shadowTables: EXPECTED.shadowTables,
      views: EXPECTED.views,
      triggers: EXPECTED.triggers,
      indexes: EXPECTED.indexes,
    },
    "the upgrade path produces the expected object counts",
  );
  assert.deepEqual(upgrade.prepare("PRAGMA foreign_key_check").all(), [], "the upgraded schema has no dangling key");
  assert.deepEqual(
    upgrade.prepare("PRAGMA integrity_check").all().map((row) => row.integrity_check),
    ["ok"],
    "the upgraded schema passes integrity_check",
  );

  // AUTOINCREMENT keeps the high-water mark after every outbox row is gone.
  upgrade.prepare("DELETE FROM platform_event_log").run();
  upgrade.prepare("DELETE FROM platform_realtime_acl").run();
  upgrade.prepare("DELETE FROM platform_function_event_payloads").run();
  upgrade.prepare("DELETE FROM platform_function_event_origins").run();
  upgrade.prepare("DELETE FROM platform_outbox").run();
  assert.equal(upgrade.prepare("SELECT count(*) AS n FROM platform_outbox").get().n, 0);
  const next = Number(
    upgrade
      .prepare(
        `INSERT INTO platform_outbox
           (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         VALUES ('upgrade-project', '', 'users.seed-user.update', 'user.update', 'user/seed-user', '{}', ?)`,
      )
      .run(STAMP).lastInsertRowid,
  );
  assert.equal(next, outboxId + 1, "the next outbox id continues above the deleted row");
});

// ---------------------------------------------------------------------------
// Re-apply hazards. Wrangler never re-runs a recorded file, but a custom
// splitter or a manual re-apply does. These scenarios assert the documented
// damage instead of accepting a bare "the statements ran".
// ---------------------------------------------------------------------------
check("re-applying 0130 keeps outbox rows but drops the 0137/0145/0202 indexes and the webhook claim", () => {
  const redo = applyAll();
  insertProject(redo, "reapply-0130");
  seedOutboxLedger(redo, "reapply-0130", { claimToken: "worker-claim" });
  const before = signature(redo);
  const source = sources.find(({ file }) => file === "0130_outbox_autoincrement.sql");
  assert.ok(source, "0130 is part of the migration set");
  applyFile(redo, source.file, source.sql);

  assert.deepEqual(
    schemaDelta(before, signature(redo)),
    {
      removed: [
        "index platform_outbox_audit",
        "index platform_outbox_delivered",
        "index platform_outbox_project_pending",
      ],
      added: [],
    },
    "0130 drops the indexes 0137/0145/0202 added to the rebuilt outbox",
  );
  assert.deepEqual(
    redo
      .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='platform_outbox' AND sql IS NOT NULL ORDER BY name")
      .all()
      .map((row) => row.name),
    ["platform_outbox_pending", "platform_outbox_realtime_cursor", "platform_outbox_transaction"],
    "0130 restores only its own three outbox indexes",
  );
  assert.deepEqual(
    redo.prepare("SELECT id, event FROM platform_outbox ORDER BY id").all().map((row) => ({ ...row })),
    [{ id: 1, event: "users.seed-user.update" }],
    "the rebuilt outbox keeps the row and its id",
  );
  for (const table of [
    "platform_event_log",
    "platform_realtime_acl",
    "platform_function_event_origins",
    "platform_function_event_payloads",
  ]) {
    assert.equal(redo.prepare(`SELECT count(*) AS n FROM ${table}`).get().n, 1, `${table} is restored`);
  }
  assert.deepEqual(
    { ...redo.prepare("SELECT outbox_id, status, claim_token FROM platform_webhook_deliveries").get() },
    { outbox_id: 1, status: "sending", claim_token: "" },
    "0130 clears claim_token on the restored delivery (M-04: the owning worker cannot settle it)",
  );
  assert.equal(
    redo.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name LIKE 'platform_outbox_rebuild_%'").get().n,
    0,
    "the scratch copies are dropped",
  );
  assert.equal(
    redo.prepare("SELECT count(*) AS n FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_outbox'").get().n,
    6,
    "0130 recreates the six outbox triggers",
  );
  assert.deepEqual(
    redo.prepare("PRAGMA integrity_check").all().map((row) => row.integrity_check),
    ["ok"],
    "the re-applied outbox passes integrity_check",
  );
});

check("re-applying 0131 keeps edges but drops the 0134 validation triggers", () => {
  const redo = applyAll();
  insertProject(redo, "reapply-0131");
  seedRecordGraph(redo, "reapply-0131");
  seedRelation(redo, "reapply-0131", "seed-record", "seed-child");
  const before = signature(redo);
  const source = sources.find(({ file }) => file === "0131_relation_integrity.sql");
  assert.ok(source, "0131 is part of the migration set");
  applyFile(redo, source.file, source.sql);

  assert.deepEqual(
    schemaDelta(before, signature(redo)),
    {
      removed: [
        "trigger platform_record_relations_child_exists",
        "trigger platform_record_relations_parent_exists",
      ],
      added: [],
    },
    "0131 drops 0134's validation triggers with the rebuilt table",
  );
  assert.equal(
    redo.prepare("SELECT count(*) AS n FROM sqlite_master WHERE type='trigger' AND tbl_name='platform_record_relations'").get().n,
    0,
    "the relation table has no validation trigger after the re-apply",
  );
  assert.deepEqual(
    redo
      .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='platform_record_relations' AND sql IS NOT NULL ORDER BY name")
      .all()
      .map((row) => row.name),
    ["platform_record_relations_child", "platform_record_relations_child_record", "platform_record_relations_parent_record"],
    "0131 restores its three relation indexes",
  );
  assert.equal(
    redo.prepare("SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'").get().strict,
    1,
    "the rebuilt relation table is still STRICT",
  );
  assert.equal(
    new Set(redo.prepare("PRAGMA foreign_key_list('platform_record_relations')").all().map((key) => key.id)).size,
    5,
    "the rebuilt relation table keeps its five cascades",
  );
  assert.deepEqual(
    redo.prepare("SELECT parent_id, child_id FROM platform_record_relations").all().map((row) => ({ ...row })),
    [{ parent_id: "seed-record", child_id: "seed-child" }],
    "the valid edge survives the rebuild",
  );
  assert.throws(
    () => seedRelation(redo, "reapply-0131", "seed-record", "missing-child"),
    /FOREIGN KEY constraint failed/,
    "without 0134 the guard is the raw foreign-key error, not relationship_value_invalid",
  );
  assert.equal(
    redo.prepare("SELECT count(*) AS n FROM platform_record_relations").get().n,
    1,
    "the rejected edge leaves the table unchanged",
  );
  assert.deepEqual(
    redo.prepare("PRAGMA integrity_check").all().map((row) => row.integrity_check),
    ["ok"],
    "the re-applied relation table passes integrity_check",
  );
});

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
    "platform_outbox_audit",
    "platform_outbox_delivered",
    "platform_outbox_pending",
    "platform_outbox_project_pending",
    "platform_outbox_realtime_cursor",
    "platform_outbox_transaction",
  ],
  "0130 restores its three outbox indexes, 0137 adds the delivered sweep, 0145 the audit sweep and 0202 the project claim",
);
assert.deepEqual(indexColumns("platform_outbox_project_pending"), ["project_id", "id"]);
assert.equal(
  db.prepare("PRAGMA index_list('platform_outbox')").all().find((index) => index.name === "platform_outbox_project_pending")
    .partial,
  1,
  "the project claim only covers undispatched rows",
);
assert.ok(
  db.prepare("PRAGMA table_info('platform_outbox')").all().some((column) => column.name === "published_at_ms"),
  "0202 adds the publish claim",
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

// ---------------------------------------------------------------------------
// A fully seeded project on a fresh full apply. Every direct foreign key to
// `platform_projects` must cascade; after the delete, no table that carries a
// `project_id` may keep a row for that project. `platform_outbox` is the
// documented exception: 0057 blanks its row instead of deleting it.
// ---------------------------------------------------------------------------
check("a fully seeded project cascades every project-scoped row after full apply", () => {
  const cascade = applyAll();
  const project = "cascade-project";
  insertProject(cascade, project);

  const { outboxId } = seedOutboxLedger(cascade, project, { claimToken: "cascade-claim" });
  cascade
    .prepare("INSERT INTO platform_project_keys (project_id, secret_digest, scopes, id) VALUES (?, ?, '[]', 'cascade-key')")
    .run(project, "a".repeat(64));
  cascade
    .prepare("INSERT INTO platform_teams (project_id, id, name, created_at, updated_at) VALUES (?, 'cascade-team', 'Cascade', ?, ?)")
    .run(project, STAMP, STAMP);
  cascade
    .prepare(
      `INSERT INTO platform_memberships
         (project_id, id, team_id, user_id, roles, confirmed, created_at, updated_at, invited_at)
       VALUES (?, 'cascade-membership', 'cascade-team', 'seed-user', '["owner"]', 1, ?, ?, ?)`,
    )
    .run(project, STAMP, STAMP, STAMP);
  cascade
    .prepare(
      `INSERT INTO platform_sessions
         (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors)
       VALUES (?, 'seed-user', 'cascade-session', ?, 1, 2, 0)`,
    )
    .run(project, "b".repeat(64));

  seedRecordGraph(cascade, project);
  seedRelation(cascade, project, "seed-record", "seed-child");

  cascade
    .prepare("INSERT INTO platform_storage_buckets (project_id, id, generation, response) VALUES (?, 'cascade-bucket', 'cascade-generation', '{}')")
    .run(project);
  cascade
    .prepare(
      `INSERT INTO platform_storage_files
         (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, response)
       VALUES (?, 'cascade-bucket', 'cascade-generation', 'cascade-file', 'files/cascade', 'ready', 0, '{}')`,
    )
    .run(project);
  cascade
    .prepare("INSERT INTO platform_compute_resources (project_id, kind, id, source_sequence) VALUES (?, 'function', 'cascade-function', '1')")
    .run(project);
  cascade
    .prepare(
      `INSERT INTO platform_compute_deployments
         (project_id, id, resource_kind, resource_id, resource_sequence, source_sequence, created_at_ms, status)
       VALUES (?, 'cascade-deployment', 'function', 'cascade-function', '1', '1', 1, 'ready')`,
    )
    .run(project);
  cascade
    .prepare(
      `INSERT INTO platform_videos
         (project_id, id, sequence, bucket_id, file_id, timeline_status, created_at, updated_at, created_at_ms, updated_at_ms, response)
       VALUES (?, 'cascade-video', 1, 'cascade-bucket', 'cascade-file', 'ready', ?, ?, 1, 1, '{}')`,
    )
    .run(project, STAMP, STAMP);
  cascade
    .prepare(
      `INSERT INTO platform_schedules
         (id, project_id, resource_type, resource_id, resource_updated_at, created_at, updated_at)
       VALUES ('cascade-schedule', ?, 'function', 'cascade-function', ?, ?, ?)`,
    )
    .run(project, STAMP, STAMP, STAMP);
  cascade.prepare("INSERT INTO platform_schedule_claims (schedule_id) VALUES ('cascade-schedule')").run();
  cascade
    .prepare(
      `INSERT INTO platform_notifications
         (project_id, id, resource_type, resource_id, created_at, updated_at)
       VALUES (?, 'cascade-notification', 'user', 'seed-user', ?, ?)`,
    )
    .run(project, STAMP, STAMP);
  cascade.prepare("INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value) VALUES (?, 'cascade.metric', 1, 1.5)").run(project);
  cascade
    .prepare(
      `INSERT INTO platform_vcs_installations
         (project_id, id, provider, provider_installation_id, created_at, updated_at)
       VALUES (?, 'cascade-vcs', 'github', '42', ?, ?)`,
    )
    .run(project, STAMP, STAMP);
  cascade
    .prepare("INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at) VALUES (?, 'smtp.password', ?, ?)")
    .run(project, STAMP, STAMP);

  const seeded = [
    "platform_project_keys",
    "platform_users",
    "platform_teams",
    "platform_memberships",
    "platform_sessions",
    "platform_database_catalog",
    "platform_collection_catalog",
    "platform_data_records",
    "platform_record_relations",
    "platform_storage_buckets",
    "platform_storage_files",
    "platform_compute_resources",
    "platform_compute_deployments",
    "platform_videos",
    "platform_schedules",
    "platform_webhooks",
    "platform_webhook_deliveries",
    "platform_notifications",
    "platform_usage_gauges",
    "platform_vcs_installations",
    "platform_project_secret_backfill",
  ];
  for (const table of seeded) {
    assert.ok(
      cascade.prepare(`SELECT count(*) AS n FROM ${table} WHERE project_id=?`).get(project).n >= 1,
      `${table} has a seeded row`,
    );
  }
  assert.equal(
    cascade.prepare("SELECT count(*) AS n FROM platform_schedule_claims WHERE schedule_id='cascade-schedule'").get().n,
    1,
    "the schedule claim is seeded",
  );

  const directProjectForeignKeys = [];
  for (const table of tableNames) {
    for (const key of cascade.prepare(`PRAGMA foreign_key_list(${JSON.stringify(table)})`).all()) {
      if (key.table === "platform_projects") {
        directProjectForeignKeys.push(`${table}.${key.from} -> ${key.on_delete}`);
      }
    }
  }
  assert.ok(
    directProjectForeignKeys.length >= 60,
    `the model declares ${directProjectForeignKeys.length} direct project foreign keys`,
  );
  assert.deepEqual(
    directProjectForeignKeys.filter((key) => !key.endsWith(" -> CASCADE")),
    [],
    "every direct project foreign key is ON DELETE CASCADE",
  );

  const tenantTables = [...tableNames].filter((table) =>
    cascade
      .prepare(`PRAGMA table_info(${JSON.stringify(table)})`)
      .all()
      .some((column) => column.name === "project_id"),
  );
  assert.ok(tenantTables.length >= 130, `the model has ${tenantTables.length} tables with a project_id`);

  const outboxIds = cascade.prepare("SELECT id FROM platform_outbox WHERE project_id=?").all(project).map((row) => row.id);
  assert.ok(outboxIds.length >= 1, "the project emitted outbox rows");
  assert.ok(outboxIds.includes(outboxId), "the outbox row seeded directly is present");

  cascade.prepare("DELETE FROM platform_projects WHERE id=?").run(project);

  // 0019 keeps token ownership after the session and project are gone so an
  // old JWT can never become valid in another project. It is the one
  // project_id-bearing ledger that intentionally survives the cascade.
  const retained = new Set(["platform_jwt_session_owners"]);
  for (const table of tenantTables) {
    if (retained.has(table)) {
      continue;
    }
    assert.equal(
      cascade.prepare(`SELECT count(*) AS n FROM ${table} WHERE project_id=?`).get(project).n,
      0,
      `${table} keeps no row for the deleted project`,
    );
  }
  assert.deepEqual(
    cascade
      .prepare("SELECT session_id, project_id FROM platform_jwt_session_owners ORDER BY session_id")
      .all()
      .map((row) => ({ ...row })),
    [{ session_id: "cascade-session", project_id: project }],
    "the JWT ownership ledger intentionally survives project deletion",
  );
  assert.equal(
    cascade.prepare("SELECT count(*) AS n FROM platform_schedule_claims WHERE schedule_id='cascade-schedule'").get().n,
    0,
    "platform_schedule_claims cascades with its schedule",
  );
  for (const id of outboxIds) {
    assert.deepEqual(
      { ...cascade.prepare("SELECT project_id, event FROM platform_outbox WHERE id=?").get(id) },
      { project_id: "", event: "" },
      "0057 blanks the outbox row instead of deleting it",
    );
  }
  assert.equal(
    cascade.prepare("SELECT count(*) AS n FROM platform_projects WHERE id='console'").get().n,
    1,
    "the seeded console project survives",
  );
  assert.deepEqual(cascade.prepare("PRAGMA foreign_key_check").all(), [], "foreign_key_check reports no violation after the cascade");
  assert.deepEqual(
    cascade.prepare("PRAGMA integrity_check").all().map((row) => row.integrity_check),
    ["ok"],
    "integrity_check reports ok after the cascade",
  );
});

if (failures.length > 0) {
  console.error(
    `migrations-replay-proof: ${scenarios - failures.length}/${scenarios} scenarios passed, ${failures.length} failed`,
  );
  for (const { scenario, error } of failures) {
    console.error(`fail ${scenario}: ${error.message}`);
  }
  process.exitCode = 1;
} else {
  console.log(`migrations-replay-proof: ${scenarios} scenarios passed`);
}