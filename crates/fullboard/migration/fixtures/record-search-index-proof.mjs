// M-01 regression proof for the record fulltext index.
//
// Usage: node crates/fullboard/migration/fixtures/record-search-index-proof.mjs
//
// The proof uses Miniflare's D1 only (no worker bundle) and runs against an
// empty in-memory database:
//   * seeds a large collection with no fulltext index yet;
//   * creates a fulltext index and a schema job, then runs the bounded,
//     resumable backfill batches until they settle;
//   * asserts the mapping delete lookup seeks the unique tuple instead of
//     scanning the FTS table;
//   * deletes the collection and asserts both the mapping and FTS rows are
//     gone, so collection deletion stays linear.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const migrations = fileURLToPath(new URL("../../worker/migrations/", import.meta.url));

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    modules: true,
    script: "export default { async fetch() { return new Response('ok'); } }",
    d1Databases: { DB: "00000000-0000-0000-0000-0000000000dd" },
  }),
);

function splitStatements(sql) {
  const statements = [];
  let buffer = "";
  let inTrigger = false;
  for (const line of sql.split("\n")) {
    if (/^\s*CREATE TRIGGER/.test(line)) inTrigger = true;
    buffer += line + "\n";
    if (inTrigger) {
      if (/^\s*END;\s*$/.test(line)) {
        statements.push(buffer.trim());
        buffer = "";
        inTrigger = false;
      }
    } else if (/;\s*$/.test(line)) {
      statements.push(buffer.trim());
      buffer = "";
    }
  }
  if (buffer.trim()) statements.push(buffer.trim());
  return statements.filter(
    (statement) => statement && !statement.split("\n").every((line) => !line.trim() || line.trim().startsWith("--")),
  );
}

async function apply(db, path) {
  for (const statement of splitStatements(readFileSync(path, "utf8"))) {
    await db.prepare(statement).run();
  }
}

try {
  const db = await runtime.getD1Database("DB");
  for (const statement of [
    "CREATE TABLE platform_projects (id TEXT PRIMARY KEY)",
    "CREATE TABLE platform_database_catalog (project_id TEXT NOT NULL, id TEXT NOT NULL, type TEXT NOT NULL, response TEXT NOT NULL, PRIMARY KEY (project_id,id))",
    "CREATE TABLE platform_collection_catalog (project_id TEXT NOT NULL, database_id TEXT NOT NULL, id TEXT NOT NULL, source_sequence INTEGER, response TEXT NOT NULL, PRIMARY KEY (project_id,database_id,id))",
    "CREATE TABLE platform_collection_schema (project_id TEXT NOT NULL, database_id TEXT NOT NULL, collection_id TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, position INTEGER NOT NULL, definition TEXT NOT NULL, mutation_token TEXT, PRIMARY KEY (project_id,database_id,collection_id,kind,key))",
    "CREATE TABLE platform_data_records (project_id TEXT NOT NULL, database_id TEXT NOT NULL, collection_id TEXT NOT NULL, id TEXT NOT NULL, source_sequence INTEGER, response TEXT NOT NULL, mutation_token TEXT, PRIMARY KEY (project_id,database_id,collection_id,id), FOREIGN KEY (project_id,database_id,collection_id) REFERENCES platform_collection_catalog (project_id,database_id,id) ON DELETE CASCADE)",
    "CREATE TABLE platform_schema_jobs (id TEXT PRIMARY KEY NOT NULL, project_id TEXT NOT NULL, database_id TEXT NOT NULL, collection_id TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, action TEXT NOT NULL, tables INTEGER NOT NULL, queued_at TEXT NOT NULL)",
    // The 0103 table shape (empty; no legacy triggers) so 0132 can rename it.
    "CREATE VIRTUAL TABLE platform_record_search USING fts5(project_id UNINDEXED, database_id UNINDEXED, collection_id UNINDEXED, record_id UNINDEXED, attribute UNINDEXED, terms, tokenize = 'unicode61 remove_diacritics 2')",
  ]) {
    await db.prepare(statement).run();
  }
  await db.batch([
    db.prepare("INSERT INTO platform_projects VALUES('p')"),
    db.prepare("INSERT INTO platform_database_catalog VALUES('p','d','legacy','{}')"),
    db.prepare("INSERT INTO platform_collection_catalog VALUES('p','d','c',1,'{}')"),
  ]);

  const count = 20_000;
  const seedStarted = Date.now();
  await db
    .prepare(
      `WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
       INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response)
       SELECT 'p','d','c','r-'||n,
              json_object('title','record '||n||CASE WHEN n%100=0 THEN ' needle' ELSE '' END)
       FROM seq`,
    )
    .bind(count)
    .run();
  const seeded = Date.now() - seedStarted;

  await apply(db, migrations + "0132_record_search_index.sql");

  // Create the fulltext index after the records, exactly like a runtime index
  // creation: status processing, one schema job, bounded backfill.
  const job = "backfill-job-1";
  await db
    .prepare("INSERT INTO platform_collection_schema VALUES('p','d','c','index','fts',1,?,?)")
    .bind(JSON.stringify({ type: "fulltext", attributes: ["title"], status: "processing" }), job)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_schema_jobs VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(job, "p", "d", "c", "index", "fts", "create", 0, new Date().toISOString())
    .run();

  const backfill = [
    {
      params: [job, "p", "d", "c", "index", "fts"],
      sql: `INSERT INTO platform_record_search_index
        (project_id, database_id, collection_id, record_id, attribute, terms, indexed)
     SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
            CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT), 0
     FROM platform_data_records r, platform_collection_schema s,
          json_each(json_extract(s.definition, '$.attributes')) attr
     WHERE s.project_id=?2 AND s.database_id=?3 AND s.collection_id=?4
       AND s.kind=?5 AND s.key=?6 AND s.mutation_token=?1
       AND r.project_id=?2 AND r.database_id=?3 AND r.collection_id=?4
       AND NOT EXISTS (SELECT 1 FROM platform_record_search_index m
                       WHERE m.project_id=r.project_id AND m.database_id=r.database_id
                         AND m.collection_id=r.collection_id AND m.record_id=r.id
                         AND m.attribute=attr.value)
       AND json_type(r.response, '$."' || attr.value || '"')='text'
       AND json_extract(r.response, '$."' || attr.value || '"')<>''
     ORDER BY r.rowid, attr.key LIMIT 500`,
    },
    {
      params: ["p", "d", "c"],
      sql: `INSERT INTO platform_record_search (rowid, terms)
     SELECT search_rowid, terms FROM platform_record_search_index
     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND indexed=0
       AND search_rowid IN (SELECT search_rowid FROM platform_record_search_index
                            WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND indexed=0
                            ORDER BY search_rowid LIMIT 500)`,
    },
    {
      params: ["p", "d", "c"],
      sql: `UPDATE platform_record_search_index SET indexed=1
     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND indexed=0
       AND search_rowid IN (SELECT search_rowid FROM platform_record_search_index
                            WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND indexed=0
                            ORDER BY search_rowid LIMIT 500)`,
    },
  ];
  let rounds = 0;
  const backfillStarted = Date.now();
  for (;;) {
    for (const { sql, params } of backfill) {
      await db.prepare(sql).bind(...params).run();
    }
    rounds += 1;
    const missing = await db
      .prepare(
        `SELECT EXISTS(SELECT 1 FROM platform_data_records r, platform_collection_schema s,
             json_each(json_extract(s.definition,'$.attributes')) attr
           WHERE s.project_id='p' AND s.key='fts'
             AND NOT EXISTS (SELECT 1 FROM platform_record_search_index m
                             WHERE m.project_id=r.project_id AND m.database_id=r.database_id
                               AND m.collection_id=r.collection_id AND m.record_id=r.id
                               AND m.attribute=attr.value)
             AND json_type(r.response, '$."'||attr.value||'"')='text'
             AND json_extract(r.response, '$."'||attr.value||'"')<>'' LIMIT 1) AS missing`,
      )
      .first();
    const pending = await db.prepare("SELECT count(*) AS n FROM platform_record_search_index WHERE indexed=0").first();
    if (missing.missing === 0 && pending.n === 0) break;
    assert.ok(rounds < 100, "the bounded backfill must settle");
  }
  const backfilled = Date.now() - backfillStarted;

  const mapped = await db.prepare("SELECT count(*) AS n FROM platform_record_search_index").first();
  const indexed = await db.prepare("SELECT count(*) AS n FROM platform_record_search").first();
  assert.equal(mapped.n, count, "one mapping row per record and attribute");
  assert.equal(indexed.n, count, "every mapping row is indexed");
  assert.ok(rounds >= count / 500, "the backfill runs in bounded batches");

  const found = await db
    .prepare(
      `SELECT count(*) AS n FROM platform_record_search
       JOIN platform_record_search_index m ON m.search_rowid=platform_record_search.rowid
       WHERE platform_record_search MATCH 'needle'
         AND m.project_id='p' AND m.database_id='d' AND m.collection_id='c' AND m.attribute='title'`,
    )
    .first();
  assert.equal(found.n, count / 100, "a search finds exactly the seeded matches");

  const deletePlan = await db
    .prepare(
      "EXPLAIN QUERY PLAN SELECT search_rowid FROM platform_record_search_index WHERE project_id='p' AND database_id='d' AND collection_id='c' AND record_id='r-1'",
    )
    .all();
  const plan = deletePlan.results.map((row) => row.detail).join(" | ");
  assert.match(plan, /USING (COVERING )?INDEX/, "the record delete seeks an index");
  assert.doesNotMatch(plan, /SCAN platform_record_search_index/, "the record delete does not scan the mapping table");

  const matchPlan = await db
    .prepare("EXPLAIN QUERY PLAN SELECT rowid FROM platform_record_search WHERE platform_record_search MATCH 'needle'")
    .all();
  assert.ok(matchPlan.results.length > 0);

  // The schema job marks the index available once the backfill settles.
  await db
    .prepare("UPDATE platform_collection_schema SET definition=json_set(definition,'$.status','available') WHERE project_id='p' AND key='fts'")
    .run();
  await db.prepare("DELETE FROM platform_schema_jobs WHERE id=?").bind(job).run();

  // A new record after the index exists is indexed by the trigger.
  await db
    .prepare("INSERT INTO platform_data_records VALUES('p','d','c','late',?,?,NULL)")
    .bind(count + 1, JSON.stringify({ title: "record late needle" }))
    .run();
  const late = await db
    .prepare(
      `SELECT count(*) AS n FROM platform_record_search
       JOIN platform_record_search_index m ON m.search_rowid=platform_record_search.rowid
       WHERE platform_record_search MATCH 'needle' AND m.record_id='late'`,
    )
    .first();
  assert.equal(late.n, 1, "the insert trigger indexes a new record");

  const deleteStarted = Date.now();
  await db.prepare("DELETE FROM platform_collection_catalog WHERE project_id='p' AND database_id='d' AND id='c'").run();
  const deleted = Date.now() - deleteStarted;
  assert.equal((await db.prepare("SELECT count(*) AS n FROM platform_record_search_index").first()).n, 0);
  assert.equal((await db.prepare("SELECT count(*) AS n FROM platform_record_search").first()).n, 0);

  console.log(
    JSON.stringify({
      proof: "record-search-index",
      records: count + 1,
      seed_ms: seeded,
      backfill_ms: backfilled,
      backfill_batches: rounds,
      collection_delete_ms: deleted,
      mapping_plan: plan,
    }),
  );
} finally {
  await runtime.dispose();
}