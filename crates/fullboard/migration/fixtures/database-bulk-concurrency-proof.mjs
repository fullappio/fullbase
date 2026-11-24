// Concurrency proof for the filtered bulk update snapshot guard and the
// documented absence of a generic request idempotency key.
//
// Usage: node crates/fullboard/migration/fixtures/database-bulk-concurrency-proof.mjs
//
// The proof runs Miniflare D1 only and mirrors the SQL issued by
// records/writes/mutations.rs:
//   * a bulk update captures its selected rows into platform_record_batch with
//     the previous response and mutation token;
//   * the write batch sets rejection='retry' when any live row differs from the
//     capture, and only updates when every row still matches;
//   * a single update that commits between the capture and the write therefore
//     survives, and the bulk retries from the new state.
//
// Idempotency: the reference Appwrite API has no generic Idempotency-Key
// header. A retried create with a client-supplied id is idempotent through the
// primary key/ON CONFLICT; a retried create with id.unique() creates a second
// resource. The last section asserts both behaviours.

import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const runtime = new Miniflare(
  convertV4MiniflareOptions({
    modules: true,
    script: "export default { async fetch() { return new Response('ok'); } }",
    d1Databases: { DB: "00000000-0000-0000-0000-0000000000ee" },
  }),
);

const scope = ["p", "d", "c"];

async function record(db, id) {
  return db
    .prepare("SELECT response, mutation_token FROM platform_data_records WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND id=?4")
    .bind(...scope, id)
    .first();
}

async function capture(db, token, id, response) {
  return db
    .prepare(
      `INSERT INTO platform_record_batch(token,position,id,response,previous,previous_token)
       SELECT ?1,0,?2,?3,stored.response,stored.mutation_token
       FROM platform_data_records stored
       WHERE stored.project_id=?4 AND stored.database_id=?5 AND stored.collection_id=?6 AND stored.id=?2`,
    )
    .bind(token, id, response, ...scope)
    .run();
}

async function guard(db, token) {
  await db
    .prepare(
      `UPDATE platform_record_batch SET rejection='retry'
       WHERE token=?1 AND position=0 AND EXISTS(
         SELECT 1 FROM platform_record_batch item
         JOIN platform_data_records stored
           ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=
              (?2,?3,?4,item.id)
         WHERE item.token=?1
           AND (stored.response IS NOT item.previous OR stored.mutation_token IS NOT item.previous_token))`,
    )
    .bind(token, ...scope)
    .run();
  return db.prepare("SELECT rejection FROM platform_record_batch WHERE token=?1 AND position=0").bind(token).first();
}

async function publish(db, token) {
  // The mutation update itself requires READY and the per-row snapshot.
  await db
    .prepare(
      `UPDATE platform_data_records AS stored SET mutation_token=?1,
         response=(SELECT item.response FROM platform_record_batch item WHERE item.token=?1 AND item.id=stored.id)
       WHERE stored.project_id=?2 AND stored.database_id=?3 AND stored.collection_id=?4
         AND EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?1 AND item.position=0 AND item.rejection IS NULL)
         AND EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?1 AND item.id=stored.id
                    AND stored.response IS item.previous AND stored.mutation_token IS item.previous_token)`,
    )
    .bind(token, ...scope)
    .run();
}

try {
  const db = await runtime.getD1Database("DB");
  await db.exec(
    "CREATE TABLE platform_data_records (project_id TEXT, database_id TEXT, collection_id TEXT, id TEXT, response TEXT, mutation_token TEXT, PRIMARY KEY(project_id,database_id,collection_id,id));" +
      "CREATE TABLE platform_record_batch (token TEXT, position INTEGER, id TEXT, response TEXT, previous TEXT, previous_token TEXT, rejection TEXT, PRIMARY KEY(token,position));",
  );

  const initial = JSON.stringify({ name: "a", count: 1 });
  await db
    .prepare("INSERT INTO platform_data_records VALUES('p','d','c','doc',?1,'t0')")
    .bind(initial)
    .run();

  // One bulk capture, then a concurrent single update.
  await capture(db, "bulk-a", "doc", JSON.stringify({ name: "a", count: 2 }));
  await db
    .prepare("UPDATE platform_data_records SET response=?1, mutation_token='t1' WHERE id='doc'")
    .bind(JSON.stringify({ name: "b", count: 1 }))
    .run();
  const stale = await guard(db, "bulk-a");
  assert.equal(stale.rejection, "retry", "a changed row rejects the bulk snapshot");
  await publish(db, "bulk-a");
  assert.deepEqual(JSON.parse((await record(db, "doc")).response), { name: "b", count: 1 }, "no lossy write happened");

  // The retry captures the new state and applies the bulk patch over it.
  await db.prepare("DELETE FROM platform_record_batch WHERE token='bulk-a'").run();
  await capture(db, "bulk-a2", "doc", JSON.stringify({ name: "b", count: 2 }));
  assert.equal((await guard(db, "bulk-a2")).rejection, null);
  await publish(db, "bulk-a2");
  assert.deepEqual(JSON.parse((await record(db, "doc")).response), { name: "b", count: 2 });

  // Two concurrent bulks that touch different fields: the second snapshot is
  // rejected after the first commits, retries, and preserves both fields.
  await capture(db, "bulk-b", "doc", JSON.stringify({ name: "b", count: 2, first: true }));
  await capture(db, "bulk-c", "doc", JSON.stringify({ name: "b", count: 2, second: true }));
  assert.equal((await guard(db, "bulk-b")).rejection, null);
  await publish(db, "bulk-b");
  assert.equal((await guard(db, "bulk-c")).rejection, "retry", "the second concurrent bulk is fenced");
  await db.prepare("DELETE FROM platform_record_batch WHERE token='bulk-c'").run();
  await capture(db, "bulk-c2", "doc", JSON.stringify({ name: "b", count: 2, first: true, second: true }));
  assert.equal((await guard(db, "bulk-c2")).rejection, null);
  await publish(db, "bulk-c2");
  assert.deepEqual(JSON.parse((await record(db, "doc")).response), {
    name: "b",
    count: 2,
    first: true,
    second: true,
  });

  // Retried creates.
  const create = (id) =>
    db
      .prepare(
        "INSERT INTO platform_data_records VALUES('p','d','c',?1,?2,'t') ON CONFLICT(project_id,database_id,collection_id,id) DO NOTHING",
      )
      .bind(id, JSON.stringify({ id }))
      .run();
  await create("client-id");
  await create("client-id");
  assert.equal(
    (await db.prepare("SELECT count(*) AS n FROM platform_data_records WHERE id='client-id'").first()).n,
    1,
    "a client-supplied id makes a retried create idempotent",
  );
  await create("unique-1");
  await create("unique-2");
  assert.equal(
    (await db.prepare("SELECT count(*) AS n FROM platform_data_records WHERE id LIKE 'unique-%'").first()).n,
    2,
    "a retried id.unique() create makes a second resource: no generic idempotency key is served",
  );

  console.log(
    JSON.stringify({
      proof: "database-bulk-concurrency",
      stale_bulk: "retry",
      concurrent_bulks_preserved: true,
      idempotent_client_id: true,
      id_unique_retry_duplicates: true,
    }),
  );
} finally {
  await runtime.dispose();
}