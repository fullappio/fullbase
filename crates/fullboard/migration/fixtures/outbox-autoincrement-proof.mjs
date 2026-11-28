// Outbox id autoincrement proof.
//
// `platform_outbox.id` is the realtime resume cursor and the key every event
// ledger stores as `outbox_id`. It was `INTEGER PRIMARY KEY` without
// AUTOINCREMENT, so retention pruning could empty the table and restart the
// allocator at id 1, hiding new events from clients that resume with an old
// cursor. `0130_outbox_autoincrement.sql` rebuilds the table as
// `INTEGER PRIMARY KEY AUTOINCREMENT` while preserving existing ids.
//
// This proof applies every migration with `node:sqlite` (foreign keys on, the
// way D1 always runs), seeds the outbox and every referencing ledger, applies
// 0130, and checks:
//   - the rebuilt table is the only schema object whose SQL changed;
//   - the final schema is byte-identical to a database migrated from scratch;
//   - every outbox row, realtime ACL, webhook delivery, function origin,
//     function payload, execution link and function job survives with its id;
//   - a realtime resume (`id > cursor`) still sees a new row after the prune;
//   - ids are never reused once the table has been emptied;
//   - the webhook fan-out, function-origin, event-log and retention-RESTRICT
//     paths still work on the rebuilt table;
//   - a control database without 0130 still restarts at id 1, so the check is
//     not vacuous.
//
// Usage:
//   node crates/fullboard/migration/fixtures/outbox-autoincrement-proof.mjs

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");
const migration = "0130_outbox_autoincrement.sql";
const files = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
if (!files.includes(migration)) {
  throw new Error(`missing ${migration} in ${migrations}`);
}

const stamp = "2026-01-01T00:00:00.000+00:00";
const digest = "a".repeat(64);

const open = () => {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys=ON;");
  return db;
};
const apply = (db, names) => {
  for (const name of names) db.exec(readFileSync(resolve(migrations, name), "utf8"));
};
const snapshot = (db) =>
  db
    .prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type,name")
    .all();
const scalar = (db, sql, ...values) => Object.values(db.prepare(sql).get(...values))[0];
const outbox = (db, id, event = "users.u1.update", audit = "user.update") =>
  db
    .prepare(
      `INSERT INTO platform_outbox
         (id,project_id,actor_id,event,audit_event,audit_resource,payload,created_at,
          dispatched_at,transaction_token,transaction_position,realtime_only)
       VALUES (?,?,?,?,?,?,?,?,?,?,?,?)`,
    )
    .run(id, "p1", "u1", event, audit, "user/u1", `{"$id":"u${id}"}`, stamp, null, null, null, 0);
const insertOutbox = (db, event = "users.u1.update", audit = "user.update") =>
  db
    .prepare(
      `INSERT INTO platform_outbox
         (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
       VALUES (?,?,?,?,?,?,?)`,
    )
    .run("p1", "u1", event, audit, "user/u1", "{}", stamp);

// 1. A control database without 0130 reproduces the bug: emptying the outbox
//    restarts the allocator at id 1.
const control = open();
apply(control, files.filter((name) => name !== migration));
control.exec("INSERT INTO platform_projects(id) VALUES('p1')");
outbox(control, 1);
outbox(control, 2);
outbox(control, 3);
control.exec("DELETE FROM platform_outbox");
insertOutbox(control);
assert.equal(scalar(control, "SELECT max(id) AS id FROM platform_outbox"), 1);
assert.match(
  scalar(control, "SELECT sql FROM sqlite_schema WHERE type='table' AND name='platform_outbox'"),
  /^CREATE TABLE platform_outbox \(/,
);
console.log("control without 0130: ids restart at 1");

// 2. A database with every migration except 0130, seeded with the ledgers that
//    reference the outbox.
const db = open();
apply(db, files.filter((name) => name !== migration));
db.exec(`
    INSERT INTO platform_projects(id) VALUES('p1');
    INSERT INTO platform_webhooks
        (project_id,id,sequence,name,url,events,secret,created_at,created_at_ms,updated_at)
    VALUES ('p1','w1',1,'hook','https://example.test/hook','["users.*"]','secret','${stamp}',1,'${stamp}');
    INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence)
    VALUES ('p1','function','f1','1');
`);
outbox(db, 1);
outbox(db, 2);
outbox(db, 3);
db.exec(`
    INSERT INTO platform_function_executions
        (sequence,project_id,function_id,function_sequence,id,created_at_ms,source_order,response,event_outbox_id)
    VALUES (1,'p1','f1','1','e1',1,1,'{}',2);
    INSERT INTO platform_event_log(outbox_id,received_at) VALUES (3,'${stamp}');
    INSERT INTO platform_realtime_acl(outbox_id,parent_acl,child_security,resource_version)
    VALUES (1,'["*"]',0,'7');
    INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body)
    VALUES (2,'p1','users.u1.update','{}');
    INSERT INTO platform_function_jobs
        (project_id,execution_id,due_at_ms,input_digest,actor_id,started_at_ms,recurring,event_outbox_id)
    VALUES ('p1','e1',1,'${digest}','u1',NULL,0,2);
`);
assert.deepEqual(
  db.prepare("SELECT id FROM platform_outbox ORDER BY id").all().map((row) => row.id),
  [1, 2, 3],
);
// The fan-out trigger already produced one candidate delivery per outbox row.
assert.deepEqual(
  db.prepare("SELECT outbox_id FROM platform_webhook_deliveries ORDER BY outbox_id").all().map((row) => row.outbox_id),
  [1, 2, 3],
);

const before = snapshot(db);

// 3. Apply the rebuild. Only the outbox table definition may change; its own
//    indexes, every dependent trigger, table and row are preserved. 0130 is a
//    one-shot drop-and-rebuild: indexes that later migrations add to the
//    outbox (`0137` delivered, `0145` audit, `0202` project claim) are dropped by the rebuild and are
//    the documented hazard (see `docs/migration-lint.md`). Re-apply those two
//    migrations afterwards and the schema converges to a fresh apply.
db.exec(readFileSync(resolve(migrations, migration), "utf8"));
const after = snapshot(db);
const afterNames = new Set(after.map((row) => `${row.type}:${row.name}`));
const lost = before
  .filter((row) => !afterNames.has(`${row.type}:${row.name}`))
  .map((row) => `${row.type}:${row.name}`)
  .sort();
assert.deepEqual(
  lost,
  ["index:platform_outbox_audit", "index:platform_outbox_delivered", "index:platform_outbox_project_pending"],
  `the rebuild lost undocumented schema objects: ${lost.join(", ")}`,
);
assert.deepEqual(
  after.filter((row) => !before.some((old) => `${old.type}:${old.name}` === `${row.type}:${row.name}`)),
  [],
  "the rebuild added schema objects",
);
const afterByKey = new Map(after.map((row) => [`${row.type}:${row.name}`, row]));
for (const row of before) {
  if (row.name === "platform_outbox" || lost.includes(`${row.type}:${row.name}`)) continue;
  const rebuilt = afterByKey.get(`${row.type}:${row.name}`);
  assert.equal(rebuilt.sql, row.sql, `schema drift in ${row.type} ${row.name}`);
  assert.equal(rebuilt.tbl_name, row.tbl_name, `rewritten owner for ${row.type} ${row.name}`);
}
const table = afterByKey.get("table:platform_outbox");
assert.match(table.sql, /id INTEGER PRIMARY KEY AUTOINCREMENT/, "the outbox id is not AUTOINCREMENT");
for (const name of [
  "platform_outbox_pending",
  "platform_outbox_realtime_cursor",
  "platform_outbox_transaction",
]) {
  assert.ok(afterByKey.has(`index:${name}`), `missing index ${name}`);
}
for (const name of [
  "platform_realtime_record_acl",
  "platform_realtime_file_acl",
  "platform_realtime_presence_acl",
  "platform_function_event_origin_inserted",
  "platform_function_event_origin_settled",
  "platform_webhook_delivery_fanout",
  "platform_user_registered",
  "platform_presence_deleted",
  "platform_session_started",
  "platform_project_catalog_delete",
]) {
  assert.ok(afterByKey.has(`trigger:${name}`), `missing trigger ${name}`);
}

// Every referencing row kept its outbox id and the links still resolve.
assert.deepEqual(
  db.prepare("SELECT id FROM platform_outbox ORDER BY id").all().map((row) => row.id),
  [1, 2, 3],
);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_realtime_acl WHERE outbox_id=1"), 1);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_webhook_deliveries WHERE outbox_id IN (1,2,3)"), 3);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_event_log WHERE outbox_id=3"), 1);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_function_event_origins WHERE outbox_id IN (1,2,3)"), 3);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_function_event_payloads WHERE outbox_id=2"), 1);
assert.equal(scalar(db, "SELECT event_outbox_id FROM platform_function_executions WHERE id='e1'"), 2);
assert.equal(scalar(db, "SELECT event_outbox_id FROM platform_function_jobs WHERE execution_id='e1'"), 2);
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);

// 0137 and 0202 are not replayable (their ALTER TABLE ADD COLUMN statements
// are not idempotent), so recreate what they and 0145 add to the outbox: two
// sweep indexes, 0202's publish-claim column and its project index. The schema
// then converges to a database migrated from scratch.
db.exec(`
    ALTER TABLE platform_outbox ADD COLUMN published_at_ms INTEGER;
    CREATE INDEX platform_outbox_project_pending ON platform_outbox (project_id, id) WHERE dispatched_at IS NULL;
    CREATE INDEX platform_outbox_delivered ON platform_outbox (dispatched_at, id)
    WHERE dispatched_at IS NOT NULL;
    CREATE INDEX IF NOT EXISTS platform_outbox_audit
    ON platform_outbox (dispatched_at, id)
    WHERE audit_event <> '' AND dispatched_at IS NOT NULL;
`);
const converged = snapshot(db);
const scratch = open();
apply(scratch, files);
assert.deepEqual(snapshot(scratch), converged);

// 4. Realtime resume: ids 1..3 exist, the first two are pruned, the next event
//    must land above the old maximum and still satisfy `id > cursor`.
const used = new Set([1, 2, 3]);
const previousMax = 3;
db.exec(`
    UPDATE platform_function_executions SET event_outbox_id=NULL WHERE event_outbox_id=2;
    DELETE FROM platform_function_jobs WHERE event_outbox_id=2;
    DELETE FROM platform_function_event_payloads WHERE outbox_id=2;
    DELETE FROM platform_realtime_acl WHERE outbox_id=1;
    DELETE FROM platform_webhook_deliveries WHERE outbox_id IN (1,2);
    DELETE FROM platform_event_log WHERE outbox_id IN (1,2);
    DELETE FROM platform_function_event_origins WHERE outbox_id IN (1,2);
    DELETE FROM platform_outbox WHERE id IN (1,2);
`);
const next = Number(insertOutbox(db).lastInsertRowid);
assert.ok(next > previousMax, `new id ${next} did not continue above ${previousMax}`);
assert.ok(!used.has(next), `id ${next} was reused`);
used.add(next);
const resumed = db
  .prepare("SELECT id FROM platform_outbox WHERE project_id=? AND id>? ORDER BY id")
  .all("p1", previousMax)
  .map((row) => row.id);
assert.deepEqual(resumed, [next], "the realtime cursor did not see the new event");
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_webhook_deliveries WHERE outbox_id=?", next), 1);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_function_event_origins WHERE outbox_id=?", next), 1);

// 5. Consumer acknowledgement and retention still work. A payload blocks the
//    outbox delete (RESTRICT); the log row goes first and the event settles
//    idempotently with `dispatched_at IS NULL`.
const retained = Number(insertOutbox(db).lastInsertRowid);
assert.ok(retained > Math.max(...used), `id ${retained} did not continue above ${Math.max(...used)}`);
assert.ok(!used.has(retained), `id ${retained} was reused`);
used.add(retained);
db.prepare(
  `INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body) VALUES(?,?,?,?)`,
).run(retained, "p1", "users.u1.update", "{}");
assert.throws(
  () => db.prepare("DELETE FROM platform_outbox WHERE id=?").run(retained),
  /FOREIGN KEY constraint failed/,
  "the payload RESTRICT guard disappeared",
);
db.prepare(
  `INSERT INTO platform_event_log(outbox_id,received_at) VALUES(?,?)
   ON CONFLICT(outbox_id) DO NOTHING`,
).run(retained, stamp);
db.prepare("UPDATE platform_outbox SET dispatched_at=? WHERE id=? AND dispatched_at IS NULL").run(stamp, retained);
assert.equal(scalar(db, "SELECT dispatched_at FROM platform_outbox WHERE id=?", retained), stamp);
db.exec(`
    DELETE FROM platform_function_event_payloads WHERE outbox_id=${retained};
    DELETE FROM platform_event_log WHERE outbox_id=${retained};
    DELETE FROM platform_outbox WHERE id=${retained};
`);

// 6. Emptying the table must not restart the allocator: this is the bug the
//    migration fixes. The next id continues above every id ever handed out.
db.exec(`
    DELETE FROM platform_function_event_origins;
    DELETE FROM platform_webhook_deliveries;
    DELETE FROM platform_realtime_acl;
    DELETE FROM platform_event_log;
    UPDATE platform_function_executions SET event_outbox_id=NULL;
    DELETE FROM platform_outbox;
`);
assert.equal(scalar(db, "SELECT count(*) AS n FROM platform_outbox"), 0);
const afterEmpty = Number(insertOutbox(db).lastInsertRowid);
assert.ok(afterEmpty > Math.max(...used), `id ${afterEmpty} did not continue above ${Math.max(...used)}`);
assert.ok(!used.has(afterEmpty), `id ${afterEmpty} was reused`);
assert.equal(db.prepare("SELECT count(DISTINCT id) AS unique_ids,count(*) AS total FROM platform_outbox").get().unique_ids, 1);
assert.deepEqual(
  db.prepare("SELECT id FROM platform_outbox WHERE project_id=? AND id>? ORDER BY id").all("p1", previousMax).map((row) => row.id),
  [afterEmpty],
  "an old cursor stopped seeing events after the table was emptied",
);

// 7. The recreated project-delete trigger still blanks the project's outbox
//    rows in place (`0057` behaviour) instead of deleting them.
db.exec("DELETE FROM platform_projects WHERE id='p1'");
const blanked = db.prepare("SELECT id,project_id,event,dispatched_at FROM platform_outbox WHERE id=?").get(afterEmpty);
assert.equal(blanked.id, afterEmpty);
assert.equal(blanked.project_id, "");
assert.equal(blanked.event, "");
assert.ok(blanked.dispatched_at, "project delete did not settle the outbox row");
assert.deepEqual(db.prepare("PRAGMA foreign_key_check").all(), []);

console.log("outbox id continues at", next, "then", retained, "then", afterEmpty);
console.log("outbox-autoincrement proof passed");