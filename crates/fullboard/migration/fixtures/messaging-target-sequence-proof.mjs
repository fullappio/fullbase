// Usage: node crates/fullboard/migration/fixtures/messaging-target-sequence-proof.mjs target/debug/fullboard-migration
// Applies every D1 migration to an in-memory SQLite database, imports two users through the real
// `users-sql` importer, and replays the Users-phase recipient pages of the worker over those targets.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node messaging-target-sequence-proof.mjs <fullboard-migration binary>");
}

// The recipient pages in crates/fullboard/worker/src/messaging/dispatch/recipients.rs.
const PAGE = 64;
const project = "parity-sequence";
const stamp = "2026-01-01T00:00:00.000+00:00";
const here = dirname(fileURLToPath(import.meta.url));

const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
const migrations = resolve(here, "../../worker/migrations");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}

db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
const provider = db.prepare(
  "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
);
provider.run(project, "apple", 1, "apns", "apns", "push", 1, "{}", stamp, stamp);
provider.run(project, "native", 2, "appwrite", "appwrite", "push", 1, "{}", stamp, stamp);

// Import two users whose targets interleave in the reference export: grouping by user would reorder them.
const imported = execFileSync(importer, ["users-sql"], {
  input: readFileSync(resolve(here, "messaging-target-sequence-users.jsonl")),
});
db.exec(imported.toString());

const target = (id, created = "2026-01-02T00:00:00.000+00:00", expired = false) => ({
  $id: id, $createdAt: created, $updatedAt: created, name: "", providerId: "",
  providerType: "push", identifier: "synthetic-" + id, expired,
});
const profile = (id, targets) => db.prepare(
  "UPDATE platform_users SET account_profile=? WHERE (project_id,id)=(?,?)",
).run(JSON.stringify({ name: id, targets }), project, id);

const ordered = () => db.prepare(
  "SELECT user_id,target_id,sequence FROM platform_messaging_target_sequences WHERE project_id=? ORDER BY sequence",
).all(project).map((row) => [row.user_id, row.target_id, row.sequence]);

// 1. The import keeps the reference sequence of every target.
assert.deepEqual(ordered(), [
  ["order-a", "order-a-1", 21],
  ["order-b", "order-b-1", 22],
  ["order-a", "order-a-2", 23],
  ["order-b", "order-b-2", 24],
  ["order-a", "order-a-3", 25],
  ["order-b", "order-b-expired", 26],
]);
console.log("imported order:", JSON.stringify(ordered()));

// 2. The view exposes that project-wide order, and the public model never gained `$sequence`.
assert.deepEqual(db.prepare(
  "SELECT user_id,id,sequence FROM platform_messaging_targets WHERE project_id=? ORDER BY sequence",
).all(project).map((row) => [row.user_id, row.id, row.sequence]), ordered());
assert.equal(db.prepare(
  "SELECT count(*) AS leaked FROM platform_messaging_targets WHERE project_id=? AND json_type(response,'$.$sequence') IS NOT NULL",
).get(project).leaked, 0);

// 3. A new target is allocated after the project high-water mark, whatever its user.
profile("order-b", [
  target("order-b-1", "2026-01-03T00:00:00.000+00:00"),
  target("order-b-2", "2026-01-05T00:00:00.000+00:00"),
  target("order-b-expired", "2026-01-07T00:00:00.000+00:00", true),
  target("order-b-3", "2026-01-09T00:00:00.000+00:00"),
]);
assert.deepEqual(ordered().at(-1), ["order-b", "order-b-3", 27]);
console.log("allocated:", JSON.stringify(ordered().at(-1)));

let sequence = 0;
const message = (id, users) => {
  sequence += 1;
  db.prepare(
    "INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data,users) VALUES(?,?,?,?,?,'push','processing','{}',?)",
  ).run(project, id, sequence, stamp, stamp, JSON.stringify(users));
  db.prepare(
    "INSERT INTO platform_messaging_delivery_plans(project_id,message_id,message_sequence,default_provider_id,default_provider_sequence,default_provider,appwrite_provider_id,appwrite_provider_sequence,touched_at_ms) VALUES(?,?,?,'apple',1,'apns','native',2,0)",
  ).run(project, id, sequence);
  return sequence;
};

// The Users phase page query of the worker: project-wide target order, then a keyset cursor.
const page = (id, instance, cursor) => db.prepare(`
  WITH job AS (
    SELECT p.*,m.provider_type,m.topics,m.users,m.targets,m.data
    FROM platform_messaging_delivery_plans p JOIN platform_messaging_messages m
     ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
    WHERE (p.project_id,p.message_id,p.message_sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND m.status='processing'
  )
  SELECT * FROM (
    SELECT printf('%020d',t.sequence) || ':' || t.user_id || ':' || t.id AS cursor,t.identifier,t.user_id
    FROM job j JOIN platform_messaging_targets t ON t.project_id=j.project_id
    WHERE t.user_id IN (SELECT value FROM json_each(j.users)) AND t.provider_type=j.provider_type
      AND coalesce(t.identifier,'')<>'' AND coalesce(json_extract(t.response,'$.expired'),0)=0
  ) WHERE cursor>?4 ORDER BY cursor LIMIT ${PAGE}`).all(project, id, instance, cursor);

const collect = (id, instance) => {
  const pages = [];
  let cursor = "";
  for (;;) {
    const rows = page(id, instance, cursor);
    pages.push(rows.map((row) => row.identifier));
    if (rows.length < PAGE) return pages;
    cursor = rows.at(-1).cursor;
  }
};

// 4. Recipients follow the creation order across users; expired targets are skipped.
message("sequence-order", ["order-a", "order-b"]);
assert.deepEqual(collect("sequence-order", 1), [[
  "synthetic-order-a-1", "synthetic-order-b-1", "synthetic-order-a-2", "synthetic-order-b-2",
  "synthetic-order-a-3", "synthetic-order-b-3",
]]);
console.log("recipients:", JSON.stringify(collect("sequence-order", 1)));

// 5. Page one holds the first 64 targets of page-a; page two starts with page-b's target.
const paged = Array.from({ length: 64 }, (_, index) => target("page-a-" + String(index).padStart(3, "0")));
db.prepare(
  "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
).run(project, "page-a", JSON.stringify({ name: "page-a", targets: paged }));
db.prepare(
  "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
).run(project, "page-b", JSON.stringify({ name: "page-b", targets: [target("page-b-000")] }));
message("sequence-pages", ["page-a", "page-b"]);
const pages = collect("sequence-pages", 2);
assert.deepEqual(pages.map((entries) => entries.length), [64, 1]);
assert.deepEqual(pages[0], paged.map((entry) => "synthetic-" + entry.$id));
assert.deepEqual(pages[1], ["synthetic-page-b-000"]);
console.log("pages:", pages.map((entries) => ({ size: entries.length, first: entries[0], last: entries.at(-1) })));

// 6. The cursor of the last target of page one resumes at the first target of page two.
const boundary = page("sequence-pages", 2, "")[63].cursor;
assert.deepEqual(page("sequence-pages", 2, boundary).map((row) => row.identifier), ["synthetic-page-b-000"]);
console.log("resume after:", boundary);