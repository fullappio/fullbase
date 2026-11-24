// Relation-table integrity proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/relation-integrity-proof.mjs
//
// Applies every D1 migration to an in-memory SQLite database (`node:sqlite`)
// and proves the rebuild in `0131_relation_integrity.sql`:
//
//   * `platform_record_relations` is `STRICT`, keeps its eight-column primary
//     key, and has project, collection and record foreign keys with
//     `ON DELETE CASCADE`;
//   * the parent/child read indexes and the two foreign-key indexes exist;
//   * two-way and one-way `manyToMany` edges are stored and read the same way;
//   * deleting a record removes every edge where it is the parent or the
//     child, and leaves the other endpoint alive;
//   * `onDelete` set-null/cascade/restrict definitions remain readable and the
//     restrict guard still sees the edge (the 403 decision stays in
//     `records/writes/deletes.rs`, not in SQLite);
//   * deleting a collection removes its edges whether it is the parent or the
//     child side, and recreating the collection starts with no stale edge;
//   * deleting a project removes its database, collections, records and edges,
//     and leaves another project with identical identifiers untouched;
//   * a relation re-import with `ON CONFLICT DO NOTHING` is idempotent and keeps
//     the original `created_at`;
//   * upgrading an old database drops the edges that cannot satisfy the new
//     foreign keys (orphaned project, collection or record) and keeps the valid
//     edges and their `created_at`.
//
// This proof does not need the Worker bundle or the migration binary. It
// applies the migration files directly and drives the same SQL the relation
// reads, the delete paths and the importer use.

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const integrityMigration = "0131_relation_integrity.sql";
const migrationFiles = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();

const project = "parity-relation-integrity";
const other = "parity-relation-integrity-other";
const database = "relations-db";
const stamp = "2026-11-24T00:00:00.000Z";

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

function openDatabase(files = migrationFiles) {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  for (const file of files) {
    db.exec(readFileSync(resolve(migrations, file), "utf8"));
  }
  return db;
}

const scalar = (db, sql, ...values) => Object.values(db.prepare(sql).get(...values))[0];
const rows = (db, sql, ...values) => db.prepare(sql).all(...values);
const edgeRows = (db, projectId) =>
  rows(
    db,
    `SELECT parent_collection_id, parent_key, parent_id,
            child_collection_id, child_key, child_id, created_at
     FROM platform_record_relations
     WHERE project_id=?
     ORDER BY parent_collection_id, parent_key, parent_id,
              child_collection_id, child_key, child_id`,
    projectId,
  ).map((row) => [
    row.parent_collection_id,
    row.parent_key,
    row.parent_id,
    row.child_collection_id,
    row.child_key,
    row.child_id,
    row.created_at,
  ]);
const edgeCount = (db, projectId) =>
  scalar(db, "SELECT count(*) FROM platform_record_relations WHERE project_id=?", projectId);

function insertEdge(db, projectId, parentCollection, parentKey, parentId, childCollection, childKey, childId, createdAt = stamp) {
  db.prepare(
    `INSERT INTO platform_record_relations
       (project_id, database_id, parent_collection_id, parent_key, parent_id,
        child_collection_id, child_key, child_id, created_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  ).run(projectId, database, parentCollection, parentKey, parentId, childCollection, childKey, childId, createdAt);
}

// Mirrors `crates/fullboard/migration/src/records.rs::emit_relations`: the
// importer derives edges from records and skips a pair whose endpoint has not
// been imported yet.
function importEdge(db, projectId, parentCollection, parentKey, parentId, childCollection, childKey, childId, createdAt = stamp) {
  return db
    .prepare(
      `INSERT INTO platform_record_relations
         (project_id, database_id, parent_collection_id, parent_key, parent_id,
          child_collection_id, child_key, child_id, created_at)
       SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
       WHERE EXISTS (SELECT 1 FROM platform_data_records
                     WHERE project_id=?1 AND database_id=?2
                       AND collection_id=?3 AND id=?5)
         AND EXISTS (SELECT 1 FROM platform_data_records
                     WHERE project_id=?1 AND database_id=?2
                       AND collection_id=?6 AND id=?8)
       ON CONFLICT DO NOTHING`,
    )
    .run(projectId, database, parentCollection, parentKey, parentId, childCollection, childKey, childId, createdAt);
}

const relationship = (key, relatedCollection, relationType, twoWay, twoWayKey, side, onDelete) =>
  JSON.stringify({
    key,
    type: "relationship",
    required: false,
    array: true,
    status: "available",
    error: "",
    relatedCollection,
    relationType,
    twoWay,
    twoWayKey,
    side,
    onDelete,
  });

function seedProject(db, projectId) {
  db.prepare("INSERT INTO platform_projects (id) VALUES (?)").run(projectId);
  db.prepare(
    "INSERT INTO platform_database_catalog (project_id, id, type, response) VALUES (?, ?, 'legacy', ?)",
  ).run(projectId, database, JSON.stringify({ $id: database, name: "Relations" }));

  const collections = [
    ["articles", "Articles"],
    ["tags", "Tags"],
    ["comments", "Comments"],
  ];
  for (const [id, name] of collections) {
    db.prepare(
      "INSERT INTO platform_collection_catalog (project_id, database_id, id, response) VALUES (?, ?, ?, ?)",
    ).run(projectId, database, id, JSON.stringify({ $id: id, databaseId: database, name }));
  }

  const schema = [
    [ "articles", "tags", relationship("tags", "tags", "manyToMany", true, "articles", "parent", "cascade") ],
    [ "articles", "similar", relationship("similar", "tags", "manyToMany", false, "similar", "parent", "setNull") ],
    [ "articles", "pinned", relationship("pinned", "tags", "manyToMany", false, "pinned", "parent", "restrict") ],
    [ "tags", "articles", relationship("articles", "articles", "manyToMany", true, "tags", "child", "cascade") ],
    [ "comments", "article", relationship("article", "articles", "manyToOne", false, "articlesByComment", "parent", "cascade") ],
    [ "comments", "tag", relationship("tag", "tags", "manyToOne", false, "tagsByComment", "parent", "setNull") ],
    [ "comments", "blockedBy", relationship("blockedBy", "tags", "manyToOne", false, "blockedComments", "parent", "restrict") ],
  ];
  schema.forEach(([collection, key, definition], position) => {
    db.prepare(
      `INSERT INTO platform_collection_schema
         (project_id, database_id, collection_id, kind, key, position, definition)
       VALUES (?, ?, ?, 'attribute', ?, ?, ?)`,
    ).run(projectId, database, collection, key, position, definition);
  });

  const records = [
    ["articles", "a1", { title: "Article one" }],
    ["articles", "a2", { title: "Article two" }],
    ["tags", "t1", { label: "Tag one" }],
    ["tags", "t2", { label: "Tag two" }],
    ["tags", "t3", { label: "Tag three" }],
    ["comments", "c1", { article: "a1", tag: "t1", blockedBy: "t3" }],
  ];
  for (const [collection, id, fields] of records) {
    db.prepare(
      "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response) VALUES (?, ?, ?, ?, ?)",
    ).run(projectId, database, collection, id, JSON.stringify({ $id: id, ...fields }));
  }
}

// ---------------------------------------------------------------------------
// 1. Fresh schema: STRICT, primary key, foreign keys and indexes.
// ---------------------------------------------------------------------------
const db = openDatabase();

assert.equal(migrationFiles.includes(integrityMigration), true, "0131 must be part of the migration set");
assert.equal(
  scalar(db, "SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'"),
  1,
  "platform_record_relations must be STRICT",
);
assert.equal(
  scalar(db, "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='platform_record_relations_integrity'"),
  0,
  "the rebuild table must be renamed",
);

const primaryKey = rows(db, "SELECT name, pk FROM pragma_table_info('platform_record_relations') WHERE pk>0 ORDER BY pk")
  .map((row) => row.name);
assert.deepEqual(primaryKey, [
  "project_id",
  "database_id",
  "parent_collection_id",
  "parent_key",
  "parent_id",
  "child_collection_id",
  "child_key",
  "child_id",
]);

const foreignKeys = new Map();
for (const row of rows(db, "PRAGMA foreign_key_list(platform_record_relations)")) {
  if (!foreignKeys.has(row.id)) {
    foreignKeys.set(row.id, []);
  }
  foreignKeys.get(row.id).push(row);
}
const foreignKeySummary = [...foreignKeys.values()]
  .map((entries) => {
    entries.sort((left, right) => left.seq - right.seq);
    return {
      table: entries[0].table,
      from: entries.map((entry) => entry.from),
      to: entries.map((entry) => entry.to),
      on_delete: entries[0].on_delete,
    };
  })
  .sort(
    (left, right) =>
      left.table.localeCompare(right.table) || left.from.join(",").localeCompare(right.from.join(",")),
  );
assert.deepEqual(foreignKeySummary, [
  {
    table: "platform_collection_catalog",
    from: ["project_id", "database_id", "child_collection_id"],
    to: ["project_id", "database_id", "id"],
    on_delete: "CASCADE",
  },
  {
    table: "platform_collection_catalog",
    from: ["project_id", "database_id", "parent_collection_id"],
    to: ["project_id", "database_id", "id"],
    on_delete: "CASCADE",
  },
  {
    table: "platform_data_records",
    from: ["project_id", "database_id", "child_collection_id", "child_id"],
    to: ["project_id", "database_id", "collection_id", "id"],
    on_delete: "CASCADE",
  },
  {
    table: "platform_data_records",
    from: ["project_id", "database_id", "parent_collection_id", "parent_id"],
    to: ["project_id", "database_id", "collection_id", "id"],
    on_delete: "CASCADE",
  },
  {
    table: "platform_projects",
    from: ["project_id"],
    to: ["id"],
    on_delete: "CASCADE",
  },
]);

const indexes = new Map(
  rows(db, "PRAGMA index_list(platform_record_relations)").map((row) => [row.name, row]),
);
const indexColumns = (name) =>
  rows(db, "SELECT name FROM pragma_index_info(?) ORDER BY seqno", name).map((row) => row.name);
assert.deepEqual(indexColumns("platform_record_relations_child"), [
  "project_id",
  "database_id",
  "child_collection_id",
  "child_key",
  "child_id",
]);
assert.deepEqual(indexColumns("platform_record_relations_parent_record"), [
  "project_id",
  "database_id",
  "parent_collection_id",
  "parent_id",
]);
assert.deepEqual(indexColumns("platform_record_relations_child_record"), [
  "project_id",
  "database_id",
  "child_collection_id",
  "child_id",
]);

const parentReadPlan = rows(
  db,
  `EXPLAIN QUERY PLAN SELECT child_id FROM platform_record_relations
   WHERE project_id=? AND database_id=? AND parent_collection_id=?
     AND parent_key=? AND parent_id=?`,
  project,
  database,
  "articles",
  "tags",
  "a1",
)
  .map((row) => row.detail)
  .join("\n");
assert.match(parentReadPlan, /sqlite_autoindex_platform_record_relations_1/);
const childReadPlan = rows(
  db,
  `EXPLAIN QUERY PLAN SELECT parent_id FROM platform_record_relations
   INDEXED BY platform_record_relations_child
   WHERE project_id=? AND database_id=? AND child_collection_id=?
     AND child_key=? AND child_id=?`,
  project,
  database,
  "tags",
  "articles",
  "t1",
)
  .map((row) => row.detail)
  .join("\n");
assert.match(childReadPlan, /platform_record_relations_child/);
pass("schema is STRICT with project/collection/record cascades and lookup indexes");

// ---------------------------------------------------------------------------
// 2. Two-way and one-way edges, cross-project isolation.
// ---------------------------------------------------------------------------
seedProject(db, project);
seedProject(db, other);

insertEdge(db, project, "articles", "tags", "a1", "tags", "articles", "t1");
insertEdge(db, project, "articles", "tags", "a2", "tags", "articles", "t2");
insertEdge(db, project, "articles", "similar", "a1", "tags", "similar", "t2");
insertEdge(db, project, "articles", "pinned", "a1", "tags", "pinned", "t3");
insertEdge(db, other, "articles", "tags", "a1", "tags", "articles", "t1");
insertEdge(db, other, "articles", "similar", "a1", "tags", "similar", "t2");

assert.deepEqual(edgeRows(db, project), [
  ["articles", "pinned", "a1", "tags", "pinned", "t3", stamp],
  ["articles", "similar", "a1", "tags", "similar", "t2", stamp],
  ["articles", "tags", "a1", "tags", "articles", "t1", stamp],
  ["articles", "tags", "a2", "tags", "articles", "t2", stamp],
]);
assert.deepEqual(edgeRows(db, other), [
  ["articles", "similar", "a1", "tags", "similar", "t2", stamp],
  ["articles", "tags", "a1", "tags", "articles", "t1", stamp],
]);

// A relation row may not name a record, collection or project that does not
// exist. A record from another project does not satisfy the composite key even
// when both projects reuse the same identifiers.
const rejects = (scenario, action) => {
  assert.throws(action, /FOREIGN KEY constraint failed|relationship_value_invalid/, scenario);
  pass(scenario);
};
rejects("unknown parent record is rejected", () =>
  insertEdge(db, project, "articles", "tags", "missing", "tags", "articles", "t1"),
);
rejects("unknown child record is rejected", () =>
  insertEdge(db, project, "articles", "tags", "a1", "tags", "articles", "missing"),
);
rejects("unknown parent collection is rejected", () =>
  insertEdge(db, project, "gone", "tags", "a1", "tags", "articles", "t1"),
);
rejects("project from another project is rejected", () =>
  insertEdge(db, "gone-project", "articles", "tags", "a1", "tags", "articles", "t1"),
);
rejects("cross-project parent record is rejected", () => {
  db.prepare(
    "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response) VALUES (?, ?, 'articles', 'other-only', '{}')",
  ).run(other, database);
  insertEdge(db, project, "articles", "tags", "other-only", "tags", "articles", "t1");
});
assert.equal(edgeCount(db, project), 4);
assert.equal(edgeCount(db, other), 2);
pass("two-way and one-way edges stay within one project");

// ---------------------------------------------------------------------------
// 3. Record deletion: both endpoints cascade, no peer record is deleted.
// ---------------------------------------------------------------------------
db.prepare("DELETE FROM platform_data_records WHERE project_id=? AND database_id=? AND collection_id='tags' AND id='t2'").run(project, database);
assert.deepEqual(edgeRows(db, project), [
  ["articles", "pinned", "a1", "tags", "pinned", "t3", stamp],
  ["articles", "tags", "a1", "tags", "articles", "t1", stamp],
]);
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='tags' AND id IN ('t1','t3')", project),
  2,
  "deleting a child record leaves the other tags alive",
);
assert.deepEqual(edgeRows(db, other), [
  ["articles", "similar", "a1", "tags", "similar", "t2", stamp],
  ["articles", "tags", "a1", "tags", "articles", "t1", stamp],
]);

db.prepare("DELETE FROM platform_data_records WHERE project_id=? AND database_id=? AND collection_id='articles' AND id='a1'").run(project, database);
assert.equal(edgeCount(db, project), 0, "deleting the parent removes its remaining edges");
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='tags' AND id IN ('t1','t3')", project),
  2,
  "deleting a parent record does not delete the related records",
);
assert.equal(edgeCount(db, other), 2, "another project keeps its edges");
pass("record delete cascades edges on both sides and keeps the peer record");

// ---------------------------------------------------------------------------
// 4. onDelete semantics: cascade/setNull/restrict are schema metadata and the
//    restrict guard still sees the junction. The cascade itself stays in Rust:
//    SQLite only removes the edge, it never deletes the related record.
// ---------------------------------------------------------------------------
const onDelete = (collection, key) => {
  const definition = scalar(
    db,
    "SELECT definition FROM platform_collection_schema WHERE project_id=? AND database_id=? AND collection_id=? AND kind='attribute' AND key=?",
    project,
    database,
    collection,
    key,
  );
  return JSON.parse(definition).onDelete;
};
assert.equal(onDelete("articles", "tags"), "cascade");
assert.equal(onDelete("articles", "similar"), "setNull");
assert.equal(onDelete("articles", "pinned"), "restrict");

insertEdge(db, project, "articles", "tags", "a2", "tags", "articles", "t1");
insertEdge(db, project, "articles", "similar", "a2", "tags", "similar", "t3");
insertEdge(db, project, "articles", "pinned", "a2", "tags", "pinned", "t3");

// The exact `pair()` junction guard from `records/writes/deletes.rs::pair()`.
const restrictGuard = (parentCollection, parentKey, parentId, childCollection, childKey) =>
  scalar(
    db,
    `SELECT EXISTS (
       SELECT 1 FROM platform_record_relations rel
       WHERE rel.project_id=? AND rel.database_id=?
         AND rel.parent_collection_id=? AND rel.parent_key=? AND rel.parent_id=?
         AND rel.child_collection_id=? AND rel.child_key=?)`,
    project,
    database,
    parentCollection,
    parentKey,
    parentId,
    childCollection,
    childKey,
  );
assert.equal(restrictGuard("articles", "pinned", "a2", "tags", "pinned"), 1);
assert.equal(restrictGuard("articles", "tags", "a2", "tags", "articles"), 1);
assert.equal(restrictGuard("articles", "similar", "a2", "tags", "similar"), 1);

// The `setNull` junction effect from `records/writes/deletes.rs`: deleting the
// declared parent unlinks the junction and the child record survives.
db.prepare(
  `DELETE FROM platform_record_relations
   WHERE project_id=? AND database_id=?
     AND parent_collection_id='articles' AND parent_key='similar' AND parent_id='a2'
     AND child_collection_id='tags' AND child_key='similar'`,
).run(project, database);
assert.equal(restrictGuard("articles", "similar", "a2", "tags", "similar"), 0);
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='tags' AND id='t3'", project),
  1,
  "setNull unlinks the edge without deleting the related record",
);

// The `cascade` join from `records/writes/cascade.rs::expand()` still finds the
// child through the rebuilt table.
const cascadeChildren = rows(
  db,
  `SELECT rel.child_collection_id, rel.child_id
   FROM platform_collection_schema a
   JOIN platform_record_relations rel
     ON rel.project_id=? AND rel.database_id=?
    AND rel.parent_collection_id=?
    AND rel.parent_key=json_extract(a.definition,'$.key')
    AND rel.parent_id=?
    AND rel.child_collection_id=json_extract(a.definition,'$.relatedCollection')
    AND rel.child_key=json_extract(a.definition,'$.twoWayKey')
   WHERE a.project_id=? AND a.database_id=? AND a.collection_id=? AND a.kind='attribute'
     AND json_extract(a.definition,'$.type')='relationship'
     AND json_extract(a.definition,'$.relationType')='manyToMany'
     AND json_extract(a.definition,'$.side')='parent'
     AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict')='cascade'`,
  project,
  database,
  "articles",
  "a2",
  project,
  database,
  "articles",
).map((row) => [row.child_collection_id, row.child_id]);
assert.deepEqual(cascadeChildren, [["tags", "t1"]]);
pass("onDelete cascade/setNull/restrict metadata and guards survive the rebuild");

// ---------------------------------------------------------------------------
// 5. Collection deletion: the parent and child sides both cascade. Recreating
//    a collection with the same identifiers starts without stale edges.
// ---------------------------------------------------------------------------
db.prepare("DELETE FROM platform_collection_catalog WHERE project_id=? AND database_id=? AND id='tags'").run(project, database);
assert.equal(edgeCount(db, project), 0, "deleting the child collection removes every edge involving it");
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='tags'", project),
  0,
  "the deleted collection records are gone too",
);
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_collection_catalog WHERE project_id=? AND database_id=? AND id='articles'", project, database),
  1,
  "the parent collection survives",
);
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='articles' AND id='a2'", project),
  1,
  "the parent record survives",
);
assert.equal(edgeCount(db, other), 2, "the other project is untouched");

db.prepare(
  "INSERT INTO platform_collection_catalog (project_id, database_id, id, response) VALUES (?, ?, 'tags', ?)",
).run(project, database, JSON.stringify({ $id: "tags", databaseId: database, name: "Tags" }));
db.prepare(
  "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response) VALUES (?, ?, 'tags', 't1', '{}')",
).run(project, database);
insertEdge(db, project, "articles", "tags", "a2", "tags", "articles", "t1");
assert.equal(edgeCount(db, project), 1, "a recreated collection starts empty");
const staleEdges = scalar(
  db,
  `SELECT count(*) FROM platform_record_relations
   WHERE project_id=? AND (
     (parent_collection_id='tags' AND parent_id NOT IN ('t1'))
     OR (child_collection_id='tags' AND child_id NOT IN ('t1')))`,
  project,
);
assert.equal(staleEdges, 0);

db.prepare("DELETE FROM platform_collection_catalog WHERE project_id=? AND database_id=? AND id='articles'").run(project, database);
assert.equal(edgeCount(db, project), 0, "deleting the parent collection removes the edge");
assert.equal(
  scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=? AND collection_id='tags' AND id='t1'", project),
  1,
  "the surviving collection keeps its record",
);
pass("collection delete cascades both sides and recreation leaves no stale edge");

// ---------------------------------------------------------------------------
// 6. Project deletion: every row of the project goes, the other project with
//    identical database/collection/record identifiers stays intact.
// ---------------------------------------------------------------------------
db.prepare(
  "INSERT INTO platform_collection_catalog (project_id, database_id, id, response) VALUES (?, ?, 'articles', ?)",
).run(project, database, JSON.stringify({ $id: "articles", databaseId: database, name: "Articles" }));
db.prepare(
  "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response) VALUES (?, ?, 'articles', 'a1', '{}')",
).run(project, database);
insertEdge(db, project, "articles", "tags", "a1", "tags", "articles", "t1");

db.prepare("DELETE FROM platform_projects WHERE id=?").run(project);
assert.equal(scalar(db, "SELECT count(*) FROM platform_projects WHERE id=?", project), 0);
assert.equal(scalar(db, "SELECT count(*) FROM platform_database_catalog WHERE project_id=?", project), 0);
assert.equal(scalar(db, "SELECT count(*) FROM platform_collection_catalog WHERE project_id=?", project), 0);
assert.equal(scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=?", project), 0);
assert.equal(edgeCount(db, project), 0, "the project delete cascades every relation edge");
assert.equal(scalar(db, "SELECT count(*) FROM platform_projects WHERE id=?", other), 1);
assert.equal(scalar(db, "SELECT count(*) FROM platform_database_catalog WHERE project_id=?", other), 1);
assert.equal(scalar(db, "SELECT count(*) FROM platform_collection_catalog WHERE project_id=?", other), 3);
assert.equal(scalar(db, "SELECT count(*) FROM platform_data_records WHERE project_id=?", other), 7);
assert.deepEqual(edgeRows(db, other), [
  ["articles", "similar", "a1", "tags", "similar", "t2", stamp],
  ["articles", "tags", "a1", "tags", "articles", "t1", stamp],
]);
assert.deepEqual(rows(db, "PRAGMA foreign_key_check"), []);
pass("project delete cascades every edge and leaves the other project intact");

// ---------------------------------------------------------------------------
// 7. Idempotent relation import.
// ---------------------------------------------------------------------------
const before = edgeRows(db, other);
const firstImport = importEdge(db, other, "articles", "tags", "a1", "tags", "articles", "t1", "2027-01-01T00:00:00.000Z");
assert.equal(firstImport.changes, 0, "the existing edge absorbs the re-import");
assert.equal(importEdge(db, other, "articles", "tags", "a1", "tags", "articles", "t1", "2028-01-01T00:00:00.000Z").changes, 0);
assert.deepEqual(edgeRows(db, other), before, "re-import keeps the original created_at");
const skipped = importEdge(db, other, "articles", "tags", "missing", "tags", "articles", "t1", "2027-01-01T00:00:00.000Z");
assert.equal(skipped.changes, 0, "an import with a missing endpoint writes nothing");
assert.equal(edgeCount(db, other), 2);
pass("relation import is idempotent and skips a missing endpoint");

// ---------------------------------------------------------------------------
// 8. Upgrade path: migrations before 0131 accept dangling edges; 0131 keeps
//    the valid edges, drops the ones that cannot satisfy the foreign keys.
// ---------------------------------------------------------------------------
const legacy = openDatabase(migrationFiles.filter((name) => name !== integrityMigration));
assert.equal(
  scalar(legacy, "SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'"),
  0,
  "the old table is not STRICT",
);
seedProject(legacy, "legacy");
seedProject(legacy, "legacy-other");
legacy.prepare(
  "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, response) VALUES ('legacy-other', ?, 'articles', 'other-only', '{}')",
).run(database);
const legacyEdge = (projectId, parentCollection, parentId, childCollection, childId, createdAt) =>
  legacy
    .prepare(
      `INSERT INTO platform_record_relations
         (project_id, database_id, parent_collection_id, parent_key, parent_id,
          child_collection_id, child_key, child_id, created_at)
       VALUES (?, ?, ?, 'tags', ?, ?, 'articles', ?, ?)`,
    )
    .run(projectId, database, parentCollection, parentId, childCollection, childId, createdAt);
legacyEdge("legacy", "articles", "a1", "tags", "t1", "2026-01-01T00:00:00.000Z");
legacyEdge("gone-project", "articles", "a1", "tags", "t1", "2026-01-02T00:00:00.000Z");
legacyEdge("legacy", "articles", "missing", "tags", "t1", "2026-01-03T00:00:00.000Z");
legacyEdge("legacy", "articles", "a1", "tags", "missing", "2026-01-04T00:00:00.000Z");
legacyEdge("legacy", "gone-collection", "a1", "tags", "t1", "2026-01-05T00:00:00.000Z");
legacyEdge("legacy", "articles", "a1", "gone-collection", "t1", "2026-01-06T00:00:00.000Z");
legacyEdge("legacy", "articles", "a1", "tags", "other-only", "2026-01-07T00:00:00.000Z");
assert.equal(edgeCount(legacy, "legacy"), 6, "the old table stores every dangling edge of the project");

legacy.exec(readFileSync(resolve(migrations, integrityMigration), "utf8"));
assert.equal(
  scalar(legacy, "SELECT strict FROM pragma_table_list WHERE name='platform_record_relations'"),
  1,
  "the upgrade table is STRICT",
);
assert.deepEqual(edgeRows(legacy, "legacy"), [
  ["articles", "tags", "a1", "tags", "articles", "t1", "2026-01-01T00:00:00.000Z"],
]);
assert.deepEqual(edgeRows(legacy, "legacy-other"), []);
assert.deepEqual(rows(legacy, "PRAGMA foreign_key_check"), []);
assert.equal(
  scalar(legacy, "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='platform_record_relations_integrity'"),
  0,
  "the rebuild table is renamed away",
);
rejects("the rebuilt table rejects a dangling edge", () =>
  legacyEdge("legacy", "articles", "missing", "tags", "t1", "2029-01-01T00:00:00.000Z"),
);
pass("upgrade keeps valid edges and drops the dangling ones");

console.log(`relation-integrity-proof: ${passed.length} scenarios passed`);