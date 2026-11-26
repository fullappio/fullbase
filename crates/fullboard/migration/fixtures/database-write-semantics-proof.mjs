// Database write semantics proof.
//
// Pins three reference behaviours of the record, transaction and schema write routes against a
// real Worker on a migrated local D1:
//
//   1. A POST/PUT/PATCH/DELETE param comes from the JSON body only. The frozen
//      `packages/http/src/Adapter/Swoole/Request.php` (`generateInput`, lines 309-315) returns the
//      payload for those methods and never the query string, so `?transactionId=` on a DELETE
//      deletes the committed record at once, URL `queries[]` on a bulk PATCH select every record,
//      `?commit=true` commits nothing, `?ttl=` keeps the default TTL and `?value=` on an increment
//      keeps the default step.
//   2. A unit upsert staged after a query mutation of the same record commits both writes
//      (`Transactions/Update.php` replays the bulk update, then the upsert over its result).
//   3. Deleting an attribute that an index uses is accepted. The reference runs on PostgreSQL,
//      whose adapter lacks `IndexArrayCast`, so `IndexDependency` never refuses
//      (`Collections/Attributes/Delete.php`), and `Workers/Databases::deleteAttribute` splices the
//      attribute (with its length and order) out of every index: an index left empty is deleted,
//      one left identical to another index is deleted, the rest are rewritten.
//
// Run after building the Worker and applying the migrations in a fresh local state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-write-semantics-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-write-semantics-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/database-write-semantics-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-write-semantics-state/v3
//
// The proof seeds one project, a project key, one legacy database, one collection with four
// indexes and three records. Every assertion is the reference contract written down as an HTTP
// status, a response field or a D1 row; it never talks to a second implementation.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node database-write-semantics-proof.mjs <worker bundle> <local D1 persistence>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "write-semantics";
const key = "standard_synthetic_write_semantics";
const stamp = "2026-03-01T00:00:00.000+00:00";
const base = "/v1/databases/ws-db/collections/ws-items";

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "write-semantics:" + scenario, status: "passed" });

function options() {
  return convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(bundle, "index.js") },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: resolve(bundle),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "write-semantics-events" },
    queueConsumers: { "write-semantics-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: "synthetic-fullboard-write-semantics-key",
    },
  });
}

function client(runtime) {
  return async function request(path, { method = "GET", body } = {}) {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
    const init = { method, headers };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, init);
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
}

const attributes = [
  { key: "tag", type: "string", size: 64, array: false, required: true },
  { key: "phase", type: "string", size: 64, array: false, required: false, default: null },
  { key: "count", type: "integer", min: 0, max: 1000, array: false, required: false, default: null },
  { key: "indexed", type: "string", size: 64, array: false, required: false, default: null },
  { key: "other", type: "string", size: 64, array: false, required: false, default: null },
].map((definition) => ({ ...definition, status: "available", error: "" }));

const indexes = [
  // Only the deleted attribute: deleted with it.
  { key: "by-indexed", type: "key", attributes: ["indexed"], lengths: [], orders: ["ASC"] },
  // Left as ([other], [DESC]), identical to solo-other: deleted.
  { key: "pair", type: "key", attributes: ["indexed", "other"], lengths: [10, 20], orders: ["ASC", "DESC"] },
  // Left as ([tag, other], [ASC, DESC]) with the length at the removed position gone: rewritten.
  { key: "trio", type: "key", attributes: ["tag", "indexed", "other"], lengths: [8, 16, 24], orders: ["ASC", "ASC", "DESC"] },
  // Does not use the attribute: untouched.
  { key: "solo-other", type: "key", attributes: ["other"], lengths: [], orders: ["DESC"] },
].map((definition) => ({ ...definition, status: "available", error: "" }));

async function seed(db) {
  const statements = [
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(
        project,
        createHash("sha256").update(key).digest("hex"),
        JSON.stringify(["documents.read", "documents.write", "collections.read", "collections.write"]),
      ),
    db
      .prepare("INSERT INTO platform_database_catalog(project_id,id,type,response) VALUES(?,?,?,?)")
      .bind(project, "ws-db", "legacy", JSON.stringify({ $id: "ws-db", name: "ws-db", enabled: true, type: "legacy" })),
    db.prepare("INSERT INTO platform_collection_catalog(project_id,database_id,id,response) VALUES(?,?,?,?)").bind(
      project,
      "ws-db",
      "ws-items",
      JSON.stringify({
        $id: "ws-items",
        $createdAt: stamp,
        $updatedAt: stamp,
        $permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
        databaseId: "ws-db",
        name: "ws-items",
        description: "",
        enabled: true,
        documentSecurity: false,
        bytesMax: 65535,
        bytesUsed: 0,
        attributes,
        indexes,
      }),
    ),
  ];
  for (const [kind, entries] of [["attribute", attributes], ["index", indexes]]) {
    entries.forEach((definition, position) => {
      statements.push(
        db
          .prepare(
            "INSERT INTO platform_collection_schema(project_id,database_id,collection_id,kind,key,position,definition) " +
              "VALUES(?,?,?,?,?,?,?)",
          )
          .bind(project, "ws-db", "ws-items", kind, definition.key, position, JSON.stringify(definition)),
      );
    });
  }
  const records = [
    ["r-a", { tag: "a", phase: "warm", count: 0, indexed: null, other: null }],
    ["r-b", { tag: "b", phase: "warm", count: 0, indexed: null, other: null }],
    ["r-c", { tag: "c", phase: "warm", count: 0, indexed: "kept-until-delete", other: "o" }],
  ];
  for (const [id, body] of records) {
    statements.push(
      db
        .prepare("INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response) VALUES(?,?,?,?,?)")
        .bind(
          project,
          "ws-db",
          "ws-items",
          id,
          JSON.stringify({ $id: id, $createdAt: stamp, $updatedAt: stamp, $permissions: ['read("any")'], ...body }),
        ),
    );
  }
  await db.batch(statements);
}

async function openTransaction(request) {
  const opened = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 300 } });
  assert.equal(opened.status, 201);
  return opened.body.$id;
}

const runtime = new Miniflare(options());
const db = await runtime.getD1Database("PLATFORM");
try {
  await seed(db);
  const request = client(runtime);

  // ------------------------------------------------ 1. write params come from the body only

  const ignored = await openTransaction(request);
  const deleted = await request(`${base}/documents/r-a?transactionId=${ignored}`, { method: "DELETE" });
  assert.equal(deleted.status, 204);
  assert.equal((await request(`${base}/documents/r-a`)).status, 404, "a query-string transactionId deletes at once");
  const untouched = await request(`/v1/databases/transactions/${ignored}`);
  assert.equal(untouched.body.operations, 0, "nothing was staged in the named transaction");
  passed("delete_ignores_query_transaction");

  const urlQuery = encodeURIComponent(JSON.stringify({ method: "equal", attribute: "$id", values: ["r-b"] }));
  const everything = await request(`${base}/documents?queries%5B%5D=${urlQuery}`, {
    method: "PATCH",
    body: { data: { phase: "everyone" } },
  });
  assert.equal(everything.status, 200);
  assert.equal(everything.body.total, 2, "URL queries do not narrow a bulk PATCH");
  assert.deepEqual(everything.body.documents.map((record) => record.phase), ["everyone", "everyone"]);
  passed("bulk_patch_ignores_query_filters");

  const queryCommit = await request(`/v1/databases/transactions/${ignored}?commit=true`, { method: "PATCH" });
  assert.equal(queryCommit.status, 400);
  assert.equal(queryCommit.body.type, "general_bad_request");
  assert.equal(queryCommit.body.message, "Either commit or rollback must be true");
  assert.equal((await request(`/v1/databases/transactions/${ignored}`)).body.status, "pending");
  passed("commit_ignores_query_flag");

  const queryTtl = await request("/v1/databases/transactions?ttl=60", { method: "POST", body: {} });
  assert.equal(queryTtl.status, 201);
  const lifetime = new Date(queryTtl.body.expiresAt).getTime() - new Date(queryTtl.body.$createdAt).getTime();
  assert.ok(Math.abs(lifetime - 300_000) < 2_000, "a query-string ttl keeps the 300 s default");
  passed("create_ignores_query_ttl");

  const stepped = await request(`${base}/documents/r-b/count/increment?value=5`, { method: "PATCH", body: {} });
  assert.equal(stepped.status, 200);
  assert.equal(stepped.body.count, 1, "a query-string value keeps the default step of 1");
  passed("increment_ignores_query_value");

  // ---------------------------------- 2. a unit upsert after a query mutation commits both

  const dependent = await openTransaction(request);
  const byQuery = await request(`${base}/documents`, {
    method: "PATCH",
    body: {
      transactionId: dependent,
      data: { phase: "from-query" },
      queries: [JSON.stringify({ method: "equal", attribute: "$id", values: ["r-b"] })],
    },
  });
  assert.equal(byQuery.status, 200);
  assert.deepEqual(byQuery.body, { total: 0, documents: [] });
  const unit = await request(`${base}/documents/r-b`, {
    method: "PUT",
    body: { transactionId: dependent, data: { tag: "from-unit" } },
  });
  assert.equal(unit.status, 201);
  const committed = await request(`/v1/databases/transactions/${dependent}`, { method: "PATCH", body: { commit: true } });
  assert.equal(committed.status, 200, JSON.stringify(committed.body));
  assert.equal(committed.body.status, "committed");
  assert.equal(committed.body.operations, 2);
  const both = await request(`${base}/documents/r-b`);
  assert.equal(both.status, 200);
  assert.equal(both.body.phase, "from-query", "the query mutation is kept");
  assert.equal(both.body.tag, "from-unit", "the unit upsert is applied over it");
  assert.equal(both.body.count, 1, "fields neither write names are kept");
  passed("unit_upsert_after_query_commits");

  // ------------------------------------------- 3. an indexed attribute can be deleted

  const removed = await request(`${base}/attributes/indexed`, { method: "DELETE" });
  assert.equal(removed.status, 204, JSON.stringify(removed.body));
  let gone = false;
  for (let attempt = 0; attempt < 100 && !gone; attempt += 1) {
    gone = (await request(`${base}/attributes/indexed`)).status === 404;
    if (!gone) {
      await new Promise((done) => setTimeout(done, 200));
    }
  }
  assert.ok(gone, "the attribute deletion settles");
  assert.equal((await request(`${base}/indexes/by-indexed`)).status, 404, "an index left empty is deleted");
  assert.equal((await request(`${base}/indexes/pair`)).status, 404, "an index left identical to another is deleted");
  const trio = await request(`${base}/indexes/trio`);
  assert.equal(trio.status, 200);
  assert.deepEqual(trio.body.attributes, ["tag", "other"]);
  assert.deepEqual(trio.body.orders, ["ASC", "DESC"]);
  assert.deepEqual(trio.body.lengths, [8, 24]);
  const solo = await request(`${base}/indexes/solo-other`);
  assert.equal(solo.status, 200);
  assert.deepEqual(solo.body.attributes, ["other"]);
  assert.deepEqual(solo.body.orders, ["DESC"]);
  const cleared = await db
    .prepare(
      "SELECT count(*) AS n FROM platform_data_records WHERE project_id=? AND json_type(response,'$.indexed') IS NOT NULL",
    )
    .bind(project)
    .first();
  assert.equal(cleared.n, 0, "no record keeps the deleted attribute");
  passed("indexed_attribute_delete_prunes_indexes");

  process.stdout.write(
    JSON.stringify({ suite: "database-write-semantics-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}
