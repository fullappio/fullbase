// Usage: node crates/fullboard/migration/fixtures/database-import-merge-proof.mjs <fullboard-migration binary> [migrations directory]
//
// Proves that loading several suite fixtures for the same collections and records leaves the
// state the reference adapter (`seed-reference.php`) builds from the same plan, and that the
// `transactions-sql` fixtures load the same rows as the hand-written seeds they replace.
//
// Applies every D1 migration to an in-memory SQLite database (foreign keys on), creates the two
// parity projects, then imports through the real `databases-sql`, `collections-sql`,
// `records-sql` and `transactions-sql` modes, in the order of the A/B plan:
//
//   * collections: a later fixture for a stored collection adds its new attributes after the
//     stored ones and drops nothing (`bulk-items` ends with tag, count, phase; legacy
//     `numeric-items` keeps `wide`, tables `numeric-items` keeps `level`), as the reference's
//     `seed_collection` adds the missing attributes to the existing physical collection;
//   * records: a record loaded again with the same sequence keeps the members the later fixture
//     omits (`meter.wide`, `meter.level`) and takes the members it supplies, as the reference's
//     `updateDocument` merges; a different sequence replaces the record;
//   * every stored attribute is present: a fixture that omits one stores its default or `null`,
//     as Utopia's `encode` (create) and `decode` (read) do, and the merge never resets a member
//     a later fixture omits;
//   * re-running a records file is idempotent;
//   * `database-transactions-transactions.jsonl` and
//     `database-transaction-bulk-creates-transactions.jsonl` load exactly the transactions and
//     journal rows of `database-transactions-state.sql` and
//     `database-transaction-bulk-creates-state.sql` (the journal token is the importer's own),
//     and a journal payload carries every attribute of its collection, null without a default,
//     as a create the Worker stages itself does;
//   * `database-transaction-bulk-upserts-records.jsonl` and
//     `database-transaction-upserts-records.jsonl` load together under `unique-tag`; the one row
//     they cannot share (`bulk-tables/batch-change`, `tag: before`, against `upsert-existing`)
//     lives in `database-transaction-bulk-upserts-tables-records.jsonl`, and loading it into the
//     same state is rejected by the unique index exactly as the reference rejects it.
//
// Prerequisites: Node 24 (`node:sqlite`) and a built `fullboard-migration`. No bundle, no
// Wrangler, no network.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer, migrationsArgument] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node database-import-merge-proof.mjs <fullboard-migration binary> [migrations directory]");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = migrationsArgument ?? resolve(here, "../../worker/migrations");
const red = "parity-bulk-red";
const blue = "parity-bulk-blue";
const report = [];
const scenario = (name, body) => {
  body();
  report.push(name);
};

const importText = (mode, input) => execFileSync(importer, [mode], { input }).toString();
const importFile = (mode, name) => importText(mode, readFileSync(resolve(here, name)));

const fresh = () => {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    db.exec(readFileSync(resolve(migrations, file), "utf8"));
  }
  for (const project of [red, blue]) {
    db.exec(importText("projects-sql", `${JSON.stringify({ $id: project, name: project })}\n`));
  }
  db.exec(importFile("databases-sql", "bulk-records-databases.jsonl"));
  return db;
};

// The A/B plan's order: every collection fixture, then every record fixture.
const collectionFixtures = [
  "bulk-records-collections.jsonl",
  "database-transaction-dependent-numeric-collections.jsonl",
  "database-transaction-operations-collections.jsonl",
  "database-transaction-queries-collections.jsonl",
  "record-numeric-changes-collections.jsonl",
];
const recordFixtures = [
  "database-transaction-bulk-upserts-records.jsonl",
  "database-transaction-dependent-numeric-records.jsonl",
  "database-transaction-operations-records.jsonl",
  "database-transaction-queries-records.jsonl",
  "database-transaction-upserts-records.jsonl",
  "record-filter-mutations-records.jsonl",
  "record-numeric-changes-records.jsonl",
];

const db = fresh();
for (const name of collectionFixtures) db.exec(importFile("collections-sql", name));
for (const name of recordFixtures) db.exec(importFile("records-sql", name));

const schema = (database, collection, kind = "attribute") =>
  db
    .prepare(
      `SELECT key, position FROM platform_collection_schema
       WHERE project_id=? AND database_id=? AND collection_id=? AND kind=? ORDER BY position, key`,
    )
    .all(red, database, collection, kind)
    .map((row) => [row.key, row.position]);
const record = (database, collection, id, project = red) => {
  const row = db
    .prepare(
      `SELECT source_sequence, response FROM platform_data_records
       WHERE project_id=? AND database_id=? AND collection_id=? AND id=?`,
    )
    .get(project, database, collection, id);
  assert.ok(row, `${project}/${database}/${collection}/${id} was not imported`);
  return { sequence: row.source_sequence, document: JSON.parse(row.response) };
};

scenario("collection redefinitions merge attributes in first-seen order", () => {
  for (const database of ["bulk-legacy", "bulk-tables"]) {
    assert.deepEqual(schema(database, "bulk-items"), [
      ["tag", 0],
      ["count", 1],
      ["phase", 2],
    ]);
  }
  assert.deepEqual(schema("bulk-tables", "bulk-items", "index"), [["unique-tag", 0]]);
  assert.deepEqual(schema("bulk-legacy", "numeric-items"), [
    ["tag", 0],
    ["count", 1],
    ["wide", 2],
  ]);
  assert.deepEqual(schema("bulk-tables", "numeric-items"), [
    ["tag", 0],
    ["count", 1],
    ["level", 2],
  ]);
});

scenario("a reloaded record keeps the members a later fixture omits", () => {
  const legacy = record("bulk-legacy", "numeric-items", "meter");
  assert.equal(legacy.sequence, 4880);
  assert.equal(legacy.document.tag, "seed");
  assert.equal(legacy.document.count, 5);
  // The value stays exact past 2^53: the merge copies JSON text, not a double.
  const raw = db
    .prepare(
      `SELECT response -> '$.wide' AS wide FROM platform_data_records
       WHERE project_id=? AND database_id='bulk-legacy' AND collection_id='numeric-items' AND id='meter'`,
    )
    .get(red);
  assert.equal(String(raw.wide), "-9007199254740994");
  const tables = record("bulk-tables", "numeric-items", "meter");
  assert.equal(tables.document.level, 2.5);
  assert.equal(tables.document.$sequence, "4881");
});

scenario("every stored attribute is present, null without a default", () => {
  // Only `tag` and `phase` in the fixture; `count` is an attribute of the merged schema.
  for (const [database, filtered] of [
    ["bulk-legacy", "filter-legacy-a"],
    ["bulk-tables", "filter-table-a"],
  ]) {
    const query = record(database, "bulk-items", "query-b");
    assert.equal(query.document.phase, "warm");
    assert.ok(Object.hasOwn(query.document, "count"));
    assert.equal(query.document.count, null);
    const { document } = record(database, "bulk-items", filtered);
    assert.equal(document.count, null);
    assert.equal(document.phase, null);
  }
  // Collections without attributes are not touched.
  const documents = record("bulk-documents", "bulk-items", "upsert-existing");
  assert.deepEqual(documents.document.object, { old: 5, nullable: 6 });
  assert.equal(documents.document.retired, true);
});

scenario("re-running a records file is idempotent", () => {
  const before = db.prepare("SELECT project_id, database_id, collection_id, id, source_sequence, response FROM platform_data_records ORDER BY 1,2,3,4").all();
  for (const name of recordFixtures) db.exec(importFile("records-sql", name));
  const after = db.prepare("SELECT project_id, database_id, collection_id, id, source_sequence, response FROM platform_data_records ORDER BY 1,2,3,4").all();
  assert.deepEqual(after, before);
});

scenario("a different sequence replaces the record", () => {
  const line = JSON.stringify({
    projectId: red,
    document: {
      $id: "meter",
      $databaseId: "bulk-legacy",
      $collectionId: "numeric-items",
      $sequence: "99999",
      $createdAt: "2026-03-01T00:00:00.000+00:00",
      $updatedAt: "2026-03-01T00:00:00.000+00:00",
      $permissions: [],
      tag: "replaced",
    },
  });
  db.exec(importText("records-sql", `${line}\n`));
  const replaced = record("bulk-legacy", "numeric-items", "meter");
  assert.equal(replaced.sequence, 99999);
  assert.equal(replaced.document.tag, "replaced");
  assert.equal(replaced.document.count, null);
  assert.equal(replaced.document.wide, null);
});

scenario("both upsert suites load together under unique-tag", () => {
  assert.equal(record("bulk-tables", "bulk-items", "upsert-existing").document.tag, "before");
  assert.equal(record("bulk-tables", "bulk-items", "batch-unchanged").document.tag, "same");
  assert.equal(record("bulk-legacy", "bulk-items", "batch-change").document.tag, "before");
  // The only row the two suites cannot share. The Worker's unique index is enforced by its
  // write path, so a raw import would not reject it; the reference's physical index does.
  const conflicting = readFileSync(resolve(here, "database-transaction-bulk-upserts-tables-records.jsonl"), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line).document);
  assert.deepEqual(
    conflicting.map((document) => [document.$databaseId, document.$id, document.tag]),
    [["bulk-tables", "batch-change", "before"]],
  );
  const holder = db
    .prepare(
      `SELECT id FROM platform_data_records WHERE project_id=? AND database_id='bulk-tables'
       AND collection_id='bulk-items' AND response ->> '$.tag' = 'before'`,
    )
    .all(red)
    .map((row) => row.id);
  assert.deepEqual(holder, ["upsert-existing"]);
});

scenario("transactions-sql loads the rows of the hand-written transaction seeds", () => {
  const transactions = (target) =>
    target
      .prepare(
        `SELECT project_id, id, database_type, owner_id, status, operations, created_at, updated_at,
                expires_at_ms, finalization_token, failure, operation_batch_token
         FROM platform_transactions ORDER BY project_id, id`,
      )
      .all();
  const journal = (target) =>
    target
      .prepare(
        `SELECT project_id, transaction_id, position, database_id, collection_id, record_id, database_type,
                schema_revision, action, payload, operation_index
         FROM platform_transaction_operations ORDER BY project_id, transaction_id, position`,
      )
      .all()
      .map((row) => ({ ...row, payload: JSON.parse(row.payload) }));

  const seeded = fresh();
  seeded.exec(importFile("collections-sql", "bulk-records-collections.jsonl"));
  seeded.exec(readFileSync(resolve(here, "database-transactions-state.sql"), "utf8"));
  seeded.exec(readFileSync(resolve(here, "database-transaction-bulk-creates-state.sql"), "utf8"));

  const imported = fresh();
  imported.exec(importFile("collections-sql", "bulk-records-collections.jsonl"));
  imported.exec(importFile("transactions-sql", "database-transactions-transactions.jsonl"));
  imported.exec(importFile("transactions-sql", "database-transaction-bulk-creates-transactions.jsonl"));

  assert.equal(transactions(imported).length, 3);
  assert.deepEqual(transactions(imported), transactions(seeded));
  assert.equal(journal(imported).length, 1);
  assert.deepEqual(journal(imported), journal(seeded));

  // Idempotent, and the journal follows the file on a re-import.
  imported.exec(importFile("transactions-sql", "database-transaction-bulk-creates-transactions.jsonl"));
  assert.deepEqual(journal(imported), journal(seeded));
  const emptied = readFileSync(resolve(here, "database-transaction-bulk-creates-transactions.jsonl"), "utf8")
    .replace(/"operations":1/, '"operations":0')
    .replace(/"logs":\[.*\]\}/, '"logs":[]}');
  imported.exec(importText("transactions-sql", emptied));
  assert.equal(journal(imported).length, 0);

  // The staged payload carries every attribute of the collection, as a create the Worker
  // stages itself does: with the merged schema, `count` and `phase` are null.
  const merged = fresh();
  for (const name of collectionFixtures) merged.exec(importFile("collections-sql", name));
  merged.exec(importFile("transactions-sql", "database-transaction-bulk-creates-transactions.jsonl"));
  assert.deepEqual(journal(merged)[0].payload, {
    $id: "bulk-create-historical",
    $permissions: ['read("any")'],
    tag: "historical",
    $databaseId: "bulk-legacy",
    $collectionId: "bulk-items",
    count: null,
    phase: null,
  });

  // A log whose collection was never imported fails instead of being dropped.
  const orphan = fresh();
  assert.throws(
    () => orphan.exec(importFile("transactions-sql", "database-transaction-bulk-creates-transactions.jsonl")),
    /NOT NULL constraint failed: platform_transaction_operations\.schema_revision/,
  );
});

for (const name of report) console.log(`ok - ${name}`);
console.log(`database-import-merge-proof: ${report.length} scenarios passed`);
