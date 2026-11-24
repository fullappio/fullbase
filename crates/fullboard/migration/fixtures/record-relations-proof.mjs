// Usage: node crates/fullboard/migration/fixtures/record-relations-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database, imports the
// `record-relations-*.jsonl` fixtures through the real `projects-sql`,
// `databases-sql`, `collections-sql` and `records-sql` modes, then proves that
// `platform_record_relations` is filled the way the live write path fills it:
//
//   * a two-way `manyToMany` (`relation-parents.children` /
//     `relation-children.parents`) derives one row, not two, although both
//     records declare the relation;
//   * a one-way `manyToMany` (`relation-parents.favorites`, `twoWay=false`)
//     derives a row from its declaring side only, with the inverse key taken
//     from the attribute definition (`twoWayKey`) although no inverse attribute
//     exists on the child collection;
//   * the read expansion of `records.rs::populate_relations` sees the links;
//   * the `manyToMany` parent arm of `records/writes/cascade.rs` reaches the
//     child through that junction and the cleanup removes the rows on both
//     endpoints;
//   * re-running `records-sql` and `record-relations-sql` is idempotent, and
//     `created_at` is derived from the source record so it does not drift.
//
// The cascade SQL is copied from `crates/fullboard/worker/src/records/writes/cascade.rs`
// (`expand`'s `manyToMany` parent arm, `delete_descendants`, `delete_junctions`);
// the fixture has no scalar cascade, so the scalar arms of the union are not
// needed. The read queries are copied from
// `crates/fullboard/worker/src/records.rs::populate_relations`.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer, migrationsArgument] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node record-relations-proof.mjs <fullboard-migration binary> [migrations directory]");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = migrationsArgument ?? resolve(here, "../../worker/migrations");
const project = "record-relations";
const database = "record-relations-db";
const parents = "relation-parents";
const children = "relation-children";

const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}

const importFile = (mode, name) =>
  execFileSync(importer, [mode], { input: readFileSync(resolve(here, name)) }).toString();
const exec = (mode, name) => db.exec(importFile(mode, name));

// The project importer takes the bare project document; the rest are wrapped.
db.exec(execFileSync(importer, ["projects-sql"], { input: `${JSON.stringify({ $id: project, name: "Record relations" })}\n` }).toString());
exec("databases-sql", "record-relations-databases.jsonl");
exec("collections-sql", "record-relations-collections.jsonl");
exec("records-sql", "record-relations-records.jsonl");

const relations = () =>
  db
    .prepare(
      `SELECT parent_collection_id, parent_key, parent_id, child_collection_id, child_key, child_id, created_at
       FROM platform_record_relations
       WHERE project_id=? AND database_id=?
       ORDER BY parent_collection_id, parent_key, parent_id, child_collection_id, child_key, child_id`,
    )
    .all(project, database)
    .map((row) => [
      row.parent_collection_id,
      row.parent_key,
      row.parent_id,
      row.child_collection_id,
      row.child_key,
      row.child_id,
      row.created_at,
    ]);

const records = () =>
  db
    .prepare("SELECT collection_id, id FROM platform_data_records WHERE project_id=? AND database_id=? ORDER BY collection_id, id")
    .all(project, database)
    .map((row) => [row.collection_id, row.id]);

const expectedRelations = [
  [parents, "children", "parent-a", children, "parents", "child-a", "2026-05-02T03:04:05.000Z"],
  [parents, "children", "parent-b", children, "parents", "child-b", "2026-05-03T03:04:05.000Z"],
  [parents, "favorites", "parent-a", children, "favoriteOf", "child-b", "2026-05-02T03:04:05.000Z"],
];
const expectedRecords = [
  [children, "child-a"],
  [children, "child-b"],
  [parents, "parent-a"],
  [parents, "parent-b"],
];

// 1. The junction index mirrors the live write path: both sides of the two-way
// relation collapse on the primary key, and the one-way side is kept too.
assert.deepEqual(records(), expectedRecords);
assert.deepEqual(relations(), expectedRelations);
console.log("imported relations:", JSON.stringify(relations()));

// 2. The read expansion used by `populate_relations` resolves both sides.
const related = (collection, key, side, id) =>
  db
    .prepare(
      side === "parent"
        ? `SELECT child_id AS id FROM platform_record_relations
           WHERE project_id=? AND database_id=? AND parent_collection_id=? AND parent_key=? AND parent_id=?
           ORDER BY child_id`
        : `SELECT parent_id AS id FROM platform_record_relations
           WHERE project_id=? AND database_id=? AND child_collection_id=? AND child_key=? AND child_id=?
           ORDER BY parent_id`,
    )
    .all(project, database, collection, key, id)
    .map((row) => row.id);

assert.deepEqual(related(parents, "children", "parent", "parent-a"), ["child-a"]);
assert.deepEqual(related(parents, "children", "parent", "parent-b"), ["child-b"]);
assert.deepEqual(related(parents, "favorites", "parent", "parent-a"), ["child-b"]);
assert.deepEqual(related(parents, "favorites", "parent", "parent-b"), []);
assert.deepEqual(related(children, "parents", "child", "child-a"), ["parent-a"]);
assert.deepEqual(related(children, "parents", "child", "child-b"), ["parent-b"]);
console.log("read expansion ok: parent-a.children -> child-a, child-b.parents -> parent-b");

// 3. A second relation-only pass adds nothing and keeps the source timestamps.
db.exec(importFile("record-relations-sql", "record-relations-records.jsonl"));
assert.deepEqual(relations(), expectedRelations);
console.log("record-relations-sql re-import: stable", relations().length);

// 4. Cascade delete of parent-a, using the worker's `manyToMany` parent arm.
const scope = `${parents}/parent-a`;
const root = "INSERT OR IGNORE INTO platform_record_delete_plan \
  (project_id, database_id, scope_id, operation_index, collection_id, record_id, depth) \
  VALUES (?1, ?2, ?3 || '/' || ?6, 0, ?3, ?6, 0)";
const expand = (depth) => `INSERT OR IGNORE INTO platform_record_delete_plan
  (project_id, database_id, scope_id, operation_index, collection_id, record_id, depth)
SELECT src.project_id, src.database_id, src.scope_id, src.operation_index,
       rel.child_collection_id, rel.child_id, src.depth + 1
FROM platform_record_delete_plan src
JOIN platform_collection_schema a ON a.project_id = src.project_id AND a.database_id = src.database_id
 AND a.collection_id = src.collection_id AND a.kind = 'attribute'
 AND json_extract(a.definition, '$.type') = 'relationship'
 AND coalesce(json_extract(a.definition, '$.status'), 'available') = 'available'
 AND coalesce(json_extract(a.definition, '$.onDelete'), 'restrict') = 'cascade'
 AND json_extract(a.definition, '$.relationType') = 'manyToMany'
 AND json_extract(a.definition, '$.side') = 'parent'
JOIN platform_record_relations rel
 ON rel.project_id = src.project_id AND rel.database_id = src.database_id
 AND rel.parent_collection_id = src.collection_id
 AND rel.parent_key = json_extract(a.definition, '$.key')
 AND rel.parent_id = src.record_id
 AND rel.child_collection_id = json_extract(a.definition, '$.relatedCollection')
 AND rel.child_key = json_extract(a.definition, '$.twoWayKey')
WHERE src.project_id = ?1 AND src.database_id = ?2
  AND src.scope_id = ?3 || '/' || ?6 AND src.operation_index = 0 AND src.depth = ${depth}
  AND NOT EXISTS (
    SELECT 1 FROM platform_record_delete_plan already
    WHERE already.project_id = src.project_id AND already.database_id = src.database_id
      AND already.scope_id = src.scope_id AND already.operation_index <= src.operation_index
      AND already.collection_id = rel.child_collection_id AND already.record_id = rel.child_id)
  AND EXISTS (
    SELECT 1 FROM platform_data_records child
    WHERE child.project_id = rel.project_id AND child.database_id = rel.database_id
      AND child.collection_id = rel.child_collection_id AND child.id = rel.child_id)`;
const cascadeBind = [project, database, parents, "synthetic-delete-permissions", "synthetic-proof", "parent-a"];

db.prepare(root).run(...cascadeBind);
for (let depth = 0; depth < 16; depth++) {
  db.prepare(expand(depth)).run(...cascadeBind);
}
assert.deepEqual(
  db.prepare("SELECT collection_id, record_id, depth FROM platform_record_delete_plan WHERE project_id=? ORDER BY depth, collection_id")
    .all(project)
    .map((row) => [row.collection_id, row.record_id, row.depth]),
  [[parents, "parent-a", 0], [children, "child-a", 1]],
);

db.prepare(
  `DELETE FROM platform_record_relations
   WHERE EXISTS (
     SELECT 1 FROM platform_record_delete_plan p
     WHERE p.project_id = platform_record_relations.project_id
       AND p.database_id = platform_record_relations.database_id
       AND p.scope_id = ?3 || '/' || ?6 AND p.operation_index = 0
       AND ((p.collection_id = platform_record_relations.parent_collection_id
             AND p.record_id = platform_record_relations.parent_id)
         OR (p.collection_id = platform_record_relations.child_collection_id
             AND p.record_id = platform_record_relations.child_id)))`,
).run(...cascadeBind);
db.prepare(
  `DELETE FROM platform_data_records
   WHERE EXISTS (
     SELECT 1 FROM platform_record_delete_plan p
     WHERE p.project_id = platform_data_records.project_id
       AND p.database_id = platform_data_records.database_id
       AND p.collection_id = platform_data_records.collection_id
       AND p.record_id = platform_data_records.id
       AND p.scope_id = ?3 || '/' || ?6 AND p.operation_index = 0 AND p.depth > 0)`,
).run(...cascadeBind);
db.prepare("DELETE FROM platform_data_records WHERE project_id=? AND database_id=? AND collection_id=? AND id=?").run(
  project,
  database,
  parents,
  "parent-a",
);
db.prepare("DELETE FROM platform_record_delete_plan WHERE project_id=? AND database_id=? AND scope_id=?").run(
  project,
  database,
  scope,
);

assert.deepEqual(records(), [[children, "child-b"], [parents, "parent-b"]]);
assert.deepEqual(relations(), [
  [parents, "children", "parent-b", children, "parents", "child-b", "2026-05-03T03:04:05.000Z"],
]);
console.log("cascade delete ok: parent-a and child-a removed, one junction left");

// 5. The record importer restores the cascade and re-import stays idempotent.
exec("records-sql", "record-relations-records.jsonl");
assert.deepEqual(records(), expectedRecords);
assert.deepEqual(relations(), expectedRelations);
db.exec(importFile("record-relations-sql", "record-relations-records.jsonl"));
assert.deepEqual(relations(), expectedRelations);
console.log("restore and re-import ok: 4 records, 3 stable junctions");