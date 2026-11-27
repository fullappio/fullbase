// Database reference-alignment proof: owner decisions 7 and 9 (docs/product-decisions.md) and
// the DocumentsDB sequence format, checked against a real Worker on a migrated local D1.
//
// What it proves, each from the frozen reference (f5ceb0b9) or bodies it returned in the A/B
// campaign:
//   * List cache (decision 7). `Collections/Documents/XList.php` caches every list read with
//     `ttl > 0` outside a transaction and without join queries, and answers
//     `X-Appwrite-Cache: miss` then `hit`: relationship selects and encrypted attributes are
//     cached too. The candidate stores such a page sealed, so the D1 row never holds the
//     plaintext. `Databases/Action.php` `withPermissionPurge()` drops the collection's cached
//     lists when an update sets document permissions in a collection with document security;
//     a data-only update, or a permission update in a collection without document security,
//     keeps serving the cached page until its TTL.
//   * Relationship-list upsert (decision 9). `Trait/Documents.php` `upsert()` relates through
//     `Hook/Relationships.php` `afterDocumentCreate()`: an upsert adds the supplied links of a
//     `oneToMany` or `manyToMany` list and keeps the others, also when it is staged in a
//     transaction and committed; a PATCH (`afterDocumentUpdate()`) replaces the list.
//   * DocumentsDB sequences. The reference answers a DocumentsDB document with a UUIDv7
//     `$sequence` (captured: `"01a21c46-6697-71a3-afc9-432e32cb43e2"`) and a legacy document
//     with its integer; immediate, bulk and committed creates each draw their own UUID, and
//     the default order stays the creation order.
//
// Usage:
//   rm -rf /tmp/fullboard-reference-alignment
//   (cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply \
//     fullboard-platform-local --local --persist-to /tmp/fullboard-reference-alignment --config wrangler.toml)
//   node crates/fullboard/migration/fixtures/database-reference-alignment-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-reference-alignment/v3
//
// The proof inserts its project and key in D1 and creates everything else through HTTP; the
// only other direct D1 write marks one string attribute as encrypted, which the HTTP attribute
// route does not offer.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-reference-alignment-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-reference-alignment";
const key = "standard_synthetic_parity_reference_alignment";
const database = "align-db";
const UUID_V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

const runtime = new Miniflare(
  convertV4MiniflareOptions({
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
    queueProducers: { EVENTS: "reference-alignment-events" },
    queueConsumers: { "reference-alignment-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: "synthetic-reference-alignment-key",
    },
  }),
);

const scenarios = [];
function check(name, body) {
  body();
  scenarios.push(name);
}

async function call(method, path, { json, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { body: text ? JSON.parse(text) : null, cache: response.headers.get("x-appwrite-cache") };
}
const request = async (method, path, options) => (await call(method, path, options)).body;

const documents = (collection) => `/databases/${database}/collections/${collection}/documents`;
const document = (collection, id) => `${documents(collection)}/${id}`;
const query = (...queries) =>
  "?" + queries.map((entry) => "queries%5B%5D=" + encodeURIComponent(JSON.stringify(entry))).join("&");
const select = (...values) => ({ method: "select", values });
const ids = (items) => items.map((item) => item.$id);
const sorted = (items) => ids(items).sort();

async function available(collection, attribute, base = `/databases/${database}`) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const state = await request("GET", `${base}/collections/${collection}/attributes/${attribute}`);
    if (state.status === "available") return state;
    if (state.status === "failed") throw new Error(`attribute ${attribute} failed: ${state.error}`);
    await new Promise((done) => setTimeout(done, 100));
  }
  throw new Error(`attribute ${attribute} did not become available`);
}

async function collection(id, { documentSecurity = false } = {}) {
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: {
      collectionId: id,
      name: id,
      documentSecurity,
      permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
    },
  });
  await request("POST", `/databases/${database}/collections/${id}/attributes/string`, {
    status: 202,
    json: { key: "note", size: 64, required: false },
  });
  await available(id, "note");
}

async function relationship(id, definition) {
  await request("POST", `/databases/${database}/collections/${id}/attributes/relationship`, {
    status: 202,
    json: definition,
  });
  await available(id, definition.key);
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(
        project,
        createHash("sha256").update(key).digest("hex"),
        JSON.stringify([
          "databases.read",
          "databases.write",
          "collections.read",
          "collections.write",
          "attributes.read",
          "attributes.write",
          "documents.read",
          "documents.write",
          "documentsdb.read",
          "documentsdb.write",
          "documentsdb.collections.read",
          "documentsdb.collections.write",
          "documentsdb.documents.read",
          "documentsdb.documents.write",
        ]),
      ),
  ]);

  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  for (const id of ["parents", "children", "tags", "secrets"]) await collection(id);
  await collection("guarded", { documentSecurity: true });
  await relationship("parents", {
    relatedCollectionId: "children",
    type: "oneToMany",
    twoWay: true,
    key: "children",
    twoWayKey: "parent",
    onDelete: "setNull",
  });
  await relationship("parents", {
    relatedCollectionId: "tags",
    type: "manyToMany",
    twoWay: true,
    key: "tags",
    twoWayKey: "parents",
    onDelete: "setNull",
  });
  for (const id of ["c1", "c2", "c3"]) {
    await request("POST", documents("children"), { status: 201, json: { documentId: id, data: { note: id } } });
  }
  for (const id of ["t1", "t2", "t3"]) {
    await request("POST", documents("tags"), { status: 201, json: { documentId: id, data: { note: id } } });
  }

  // ------------------------------------------------------- decision 9: upsert keeps the links
  await request("PUT", document("parents", "p1"), { json: { data: { note: "one", children: ["c1"], tags: ["t1"] } } });
  const second = await request("PUT", document("parents", "p1"), {
    json: { data: { note: "two", children: ["c2"], tags: ["t2"] } },
  });
  const c1Kept = await request("GET", document("children", "c1"));
  check("an upsert adds the supplied links and keeps the others", () => {
    assert.deepEqual(sorted(second.children), ["c1", "c2"]);
    assert.deepEqual(sorted(second.tags), ["t1", "t2"]);
    assert.equal(c1Kept.parent, "p1");
  });

  await request("PATCH", document("parents", "p1"), { json: { data: { children: ["c3"], tags: ["t3"] } } });
  const patched = await request("GET", document("parents", "p1") + query(select("*", "children.*", "tags.*")));
  const c1Detached = await request("GET", document("children", "c1"));
  check("a PATCH still replaces the list", () => {
    assert.deepEqual(ids(patched.children), ["c3"]);
    assert.deepEqual(ids(patched.tags), ["t3"]);
    assert.equal(c1Detached.parent, null);
  });

  const tx = await request("POST", "/databases/transactions", { status: 201, json: { ttl: 120 } });
  await request("PUT", document("parents", "p1"), {
    status: 201,
    json: { data: { note: "three", children: ["c1"], tags: ["t1"] }, transactionId: tx.$id },
  });
  await request("PATCH", `/databases/transactions/${tx.$id}`, { json: { commit: true } });
  const committed = await request("GET", document("parents", "p1") + query(select("*", "children.*", "tags.*")));
  check("a committed upsert keeps the links too", () => {
    assert.equal(committed.note, "three");
    assert.deepEqual(sorted(committed.children), ["c1", "c3"]);
    assert.deepEqual(sorted(committed.tags), ["t1", "t3"]);
  });

  // ------------------------------------------------------------- decision 7: the list cache
  const related = documents("parents") + query(select("*", "children.*")) + "&ttl=60";
  const relatedMiss = await call("GET", related);
  const relatedHit = await call("GET", related);
  const uncached = await call("GET", documents("parents") + query(select("*", "children.*")));
  check("a relationship select is cached", () => {
    assert.equal(relatedMiss.cache, "miss");
    assert.equal(relatedHit.cache, "hit");
    assert.deepEqual(relatedHit.body, relatedMiss.body);
    assert.deepEqual(sorted(relatedHit.body.documents[0].children), ["c1", "c3"]);
    assert.equal(uncached.cache, null, "ttl=0 answers without the header");
  });

  // An encrypted attribute: the HTTP attribute route has no `encrypt`, so mark it in D1.
  await db
    .prepare(
      `UPDATE platform_collection_schema
       SET definition = json_set(definition, '$.encrypt', json('true'), '$.filters', json('["encrypt"]')),
           validation = CASE WHEN validation IS NULL THEN NULL
                        ELSE json_set(validation, '$.encrypt', json('true'), '$.filters', json('["encrypt"]')) END
       WHERE project_id = ? AND database_id = ? AND collection_id = 'secrets' AND key = 'note'`,
    )
    .bind(project, database)
    .run();
  const plaintext = "synthetic plaintext that never reaches the cache";
  await request("POST", documents("secrets"), { status: 201, json: { documentId: "s1", data: { note: plaintext } } });
  const secrets = documents("secrets") + "?ttl=60";
  const secretMiss = await call("GET", secrets);
  const secretHit = await call("GET", secrets);
  const rows = (
    await db
      .prepare("SELECT documents FROM platform_list_cache WHERE project_id = ? AND collection_id = 'secrets' AND kind = 'documents'")
      .bind(project)
      .all()
  ).results;
  check("an encrypted list is cached sealed and answered in plaintext", () => {
    assert.equal(secretMiss.cache, "miss");
    assert.equal(secretHit.cache, "hit");
    assert.equal(secretHit.body.documents[0].note, plaintext);
    assert.equal(rows.length, 1);
    assert.equal(rows[0].documents.includes(plaintext), false, "the cached row holds no plaintext");
    assert.equal(JSON.parse(rows[0].documents).length, 1, "one sealed envelope");
  });

  await request("POST", documents("guarded"), {
    status: 201,
    json: { documentId: "g1", data: { note: "first" }, permissions: ['read("any")'] },
  });
  const guarded = documents("guarded") + "?ttl=60";
  assert.equal((await call("GET", guarded)).cache, "miss");
  await request("PATCH", document("guarded", "g1"), { json: { data: { note: "second" } } });
  const stale = await call("GET", guarded);
  await request("PATCH", document("guarded", "g1"), { json: { permissions: ['read("any")', 'update("any")'] } });
  const purged = await call("GET", guarded);
  const plainList = documents("tags") + "?ttl=60";
  assert.equal((await call("GET", plainList)).cache, "miss");
  await request("PATCH", document("tags", "t1"), { json: { permissions: ['read("any")'] } });
  const plainKept = await call("GET", plainList);
  check("a permission write purges a document-security collection only", () => {
    assert.equal(stale.cache, "hit");
    assert.equal(stale.body.documents[0].note, "first", "a data write leaves the cached page");
    assert.equal(purged.cache, "miss");
    assert.equal(purged.body.documents[0].note, "second");
    assert.equal(plainKept.cache, "hit");
  });

  // ------------------------------------------------------------ DocumentsDB UUIDv7 sequences
  await request("POST", "/documentsdb", { status: 201, json: { databaseId: "align-docs", name: "Documents" } });
  await request("POST", "/documentsdb/align-docs/collections", {
    status: 201,
    json: {
      collectionId: "items",
      name: "Items",
      permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
    },
  });
  const items = "/documentsdb/align-docs/collections/items/documents";
  const d1 = await request("POST", items, { status: 201, json: { documentId: "d1", data: { name: "first" } } });
  const d1Read = await request("GET", `${items}/d1`);
  const bulk = await request("POST", items, {
    status: 201,
    json: { documents: [{ $id: "d2", name: "second" }, { $id: "d3", name: "third" }] },
  });
  const docsTx = await request("POST", "/documentsdb/transactions", { status: 201, json: { ttl: 120 } });
  await request("POST", items, {
    status: 201,
    json: { documentId: "d4", data: { name: "fourth" }, transactionId: docsTx.$id },
  });
  await request("PATCH", `/documentsdb/transactions/${docsTx.$id}`, { json: { commit: true } });
  const listed = await request("GET", items);
  const legacy = await request("GET", document("children", "c1"));
  check("a DocumentsDB document answers a UUIDv7 sequence, a legacy one its integer", () => {
    assert.match(d1.$sequence, UUID_V7);
    assert.equal(d1Read.$sequence, d1.$sequence);
    for (const created of bulk.documents) assert.match(created.$sequence, UUID_V7);
    assert.notEqual(bulk.documents[0].$sequence, bulk.documents[1].$sequence, "each row draws its own UUID");
    assert.deepEqual(ids(listed.documents), ["d1", "d2", "d3", "d4"], "the default order is the creation order");
    for (const item of listed.documents) assert.match(item.$sequence, UUID_V7);
    assert.equal(new Set(listed.documents.map((item) => item.$sequence)).size, 4);
    assert.match(legacy.$sequence, /^[0-9]+$/);
  });

  for (const name of scenarios) console.log(`ok - ${name}`);
  console.log(`database-reference-alignment-proof: ${scenarios.length} checks passed`);
} finally {
  await runtime.dispose();
}
