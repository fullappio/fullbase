// Record decode proof: how a record reads back and how a few refusals read, as the frozen
// reference answers them.
//
// What it proves, each against the reference (utopia-php/database 10.1.4 inside the reference
// image, and bodies captured from the reference during the A/B campaign):
//   * `Database::decode()` reads a `null` array attribute as `[]` (`Database.php`, `$value =
//     is_null($value) ? [] : $value`) on a create, an upsert, a get and a list, while the stored
//     value stays `null`, so `isNull()` still matches the record.
//   * `decode()` sets every attribute of the schema: a record stored before an attribute was
//     added reads it as `null`, unless a `select` leaves it out.
//   * A bulk update with an operator persists every matched record (`updateDocuments()` writes
//     each batch) and answers with the selected keys only: an operator batch is refetched with
//     the selections alone.
//   * `Validator\Query\Filter` names the reason of a refused filter value: `Invalid query: Query
//     value is invalid for attribute "count"`, and `Utopia\Validator\Range` describes a refused
//     list `ttl` as `Value must be a valid range between 0 and 86,400`.
//   * A deferred create may nest a document in a nested document: it answers 201 with the
//     pending view (empty `$sequence`, `$createdAt`, `$updatedAt` at both levels, the
//     `cascade_tx_*`/`nested_depth_deferred_*` bodies of the A/B campaign) and the commit creates
//     both levels, each linked to its parent.
//   * A create leaves out the unnamed virtual key of a relationship to its own collection
//     (`cascade_setup_s1`) while other virtual keys read `[]`, and a select
//     of an unknown relationship path is refused as `Attribute not found in schema: <key>`
//     (`relationship_delete_cascade_child_intact`).
//   * A staged update over staged increments answers a whole integer attribute as an integer,
//     like the reference (`dependent_numeric_legacy_chain_later_patch`).
//
// Usage:
//   rm -rf /tmp/fullboard-decode-proof
//   (cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply \
//     fullboard-platform-local --local --persist-to /tmp/fullboard-decode-proof --config wrangler.toml)
//   node crates/fullboard/migration/fixtures/database-decode-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-decode-proof/v3
//
// The proof creates its project key, database, collections and records through HTTP.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node database-decode-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-decode";
const key = "standard_synthetic_parity_decode";
const database = "decode-db";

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
    queueProducers: { EVENTS: "decode-events" },
    queueConsumers: { "decode-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-decode-key" },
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
  return { body: text ? JSON.parse(text) : null, text };
}
const request = async (method, path, options) => (await call(method, path, options)).body;

const documents = (collection) => `/databases/${database}/collections/${collection}/documents`;
const document = (collection, id) => `${documents(collection)}/${id}`;
const queries = (...items) => "?" + items.map((item) => "queries[]=" + encodeURIComponent(JSON.stringify(item))).join("&");

async function available(collection, attribute) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const state = await request("GET", `/databases/${database}/collections/${collection}/attributes/${attribute}`);
    if (state.status === "available") return state;
    if (state.status === "failed") throw new Error(`attribute ${attribute} failed: ${state.error}`);
    await new Promise((done) => setTimeout(done, 100));
  }
  throw new Error(`attribute ${attribute} did not become available`);
}

async function attribute(collection, type, definition) {
  await request("POST", `/databases/${database}/collections/${collection}/attributes/${type}`, {
    status: 202,
    json: definition,
  });
  await available(collection, definition.key);
}

async function openTransaction() {
  return (await request("POST", "/databases/transactions", { status: 201, json: { ttl: 300 } })).$id;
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
        JSON.stringify(["databases.read", "databases.write", "collections.read", "collections.write", "documents.read", "documents.write"]),
      ),
  ]);
  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  for (const collection of ["items", "parents", "children", "chapters", "nodes"]) {
    await request("POST", `/databases/${database}/collections`, {
      status: 201,
      json: { collectionId: collection, name: collection, documentSecurity: true, permissions: [] },
    });
    await attribute(collection, "string", { key: "tag", size: 32, required: false });
  }
  await attribute("items", "string", { key: "tokens", size: 16, required: false, array: true });
  await attribute("items", "integer", { key: "count", required: false, min: 0, max: 100 });
  const open = ['read("any")', 'update("any")'];

  // ------------------------------------------------------------------ null arrays read as []
  const created = await request("POST", documents("items"), {
    status: 201,
    json: { documentId: "plain", data: { tag: "plain", count: 5 }, permissions: open },
  });
  const upserted = await request("PUT", document("items", "upserted"), {
    json: { data: { tag: "upserted", tokens: null, count: 1 }, permissions: open },
  });
  const read = await request("GET", document("items", "plain"));
  const listed = await request("GET", documents("items") + queries({ method: "orderAsc", attribute: "$id" }));
  const nulls = await request("GET", documents("items") + queries({ method: "isNull", attribute: "tokens" }));
  check("a null array attribute reads as [] and still matches isNull", () => {
    assert.deepEqual(created.tokens, []);
    assert.deepEqual(upserted.tokens, []);
    assert.deepEqual(read.tokens, []);
    assert.deepEqual(listed.documents.map((item) => item.tokens), [[], []]);
    assert.deepEqual(nulls.documents.map((item) => item.$id).sort(), ["plain", "upserted"]);
  });

  // ----------------------------------------------------- a later attribute reads as null
  await attribute("items", "string", { key: "late", size: 16, required: false });
  const late = await request("GET", document("items", "plain"));
  const projected = await request("GET", document("items", "plain") + queries({ method: "select", values: ["tag"] }));
  check("an attribute added after the record reads as null unless a select leaves it out", () => {
    assert.ok(Object.hasOwn(late, "late"));
    assert.equal(late.late, null);
    assert.ok(!Object.hasOwn(projected, "late"));
    assert.ok(!Object.hasOwn(projected, "tokens"));
  });

  // ----------------------------------------------- a bulk operator update persists every row
  const bulk = await request("PATCH", documents("items"), {
    json: {
      data: { count: JSON.stringify({ method: "increment", attribute: "", values: [2] }) },
      queries: [JSON.stringify({ method: "select", values: ["tag"] }), JSON.stringify({ method: "orderAsc", attribute: "$id" })],
    },
  });
  const plainAfter = await request("GET", document("items", "plain"));
  const upsertedAfter = await request("GET", document("items", "upserted"));
  check("a bulk operator update persists every row and answers the selected keys", () => {
    assert.equal(bulk.total, 2);
    assert.deepEqual(bulk.documents.map((item) => item.tag), ["plain", "upserted"]);
    assert.ok(bulk.documents.every((item) => !Object.hasOwn(item, "count")));
    assert.equal(plainAfter.count, 7);
    assert.equal(upsertedAfter.count, 3);
  });

  // -------------------------------------------------------------------- refusal reasons
  const mistyped = await request("GET", documents("items") + queries({ method: "equal", attribute: "count", values: ["x"] }), {
    status: 400,
  });
  const ttl = await request("GET", documents("items") + "?ttl=86401", { status: 400 });
  check("a refused filter value and a refused ttl carry the reference reason", () => {
    assert.equal(mistyped.type, "general_query_invalid");
    assert.equal(mistyped.message, 'Invalid query: Query value is invalid for attribute "count"');
    assert.equal(ttl.type, "general_argument_invalid");
    assert.equal(ttl.message, "Invalid `ttl` param: Value must be a valid range between 0 and 86,400");
  });

  // ------------------------------------------------ a deferred create nested two levels deep
  await request("POST", `/databases/${database}/collections/parents/attributes/relationship`, {
    status: 202,
    json: { relatedCollectionId: "children", type: "oneToMany", twoWay: true, key: "children", twoWayKey: "parent", onDelete: "cascade" },
  });
  await available("parents", "children");
  await request("POST", `/databases/${database}/collections/children/attributes/relationship`, {
    status: 202,
    json: { relatedCollectionId: "chapters", type: "oneToMany", twoWay: true, key: "chapters", twoWayKey: "chapter", onDelete: "setNull" },
  });
  await available("children", "chapters");
  await request("POST", `/databases/${database}/collections/nodes/attributes/relationship`, {
    status: 202,
    json: { relatedCollectionId: "nodes", type: "oneToMany", twoWay: true, key: "children", twoWayKey: "parent", onDelete: "cascade" },
  });
  await available("nodes", "children");
  const lone = await request("POST", documents("parents"), {
    status: 201,
    json: { documentId: "lone", data: { tag: "lone" }, permissions: open },
  });
  const node = await request("POST", documents("nodes"), {
    status: 201,
    json: { documentId: "node", data: { tag: "node" }, permissions: open },
  });
  const unknown = await request("GET", document("parents", "lone") + queries({ method: "select", values: ["*", "gone.*"] }), {
    status: 400,
  });
  check("a create answers only the relationships it named and a select names an unknown attribute", () => {
    assert.deepEqual(lone.children, []);
    assert.ok(!Object.hasOwn(node, "children"));
    assert.equal(unknown.message, "Invalid query: Attribute not found in schema: gone");
  });

  const deferred = await openTransaction();
  const pending = await request("POST", documents("parents"), {
    status: 201,
    json: {
      documentId: "deep",
      transactionId: deferred,
      permissions: open,
      data: { tag: "deep", children: [{ $id: "deep-book", tag: "book", chapters: [{ $id: "deep-chapter", tag: "chapter" }] }] },
    },
  });
  const committed = await request("PATCH", `/databases/transactions/${deferred}`, { json: { commit: true } });
  const book = await request("GET", document("children", "deep-book"));
  const chapter = await request("GET", document("chapters", "deep-chapter"));
  check("a deferred create nests two levels and the commit links both", () => {
    assert.equal(pending.$id, "deep");
    assert.equal(pending.children[0].$id, "deep-book");
    assert.equal(pending.children[0].$sequence, "");
    assert.equal(pending.children[0].chapters[0].$id, "deep-chapter");
    assert.equal(pending.children[0].chapters[0].$sequence, "");
    assert.equal(pending.children[0].chapters[0].$createdAt, "");
    assert.equal(committed.status, "committed");
    assert.equal(book.parent, "deep");
    assert.equal(chapter.chapter, "deep-book");
    assert.equal(chapter.tag, "chapter");
  });

  // ------------------------------------------------ a whole integer of a pending view
  const numeric = await openTransaction();
  await request("PATCH", `${document("items", "plain")}/count/increment`, { json: { value: 1.5, transactionId: numeric } });
  await request("PATCH", `${document("items", "plain")}/count/decrement`, { json: { value: 0.5, transactionId: numeric } });
  const view = await call("PATCH", document("items", "plain"), { json: { data: { tag: "after" }, transactionId: numeric } });
  await request("PATCH", `/databases/transactions/${numeric}`, { json: { rollback: true } });
  check("a staged update answers a whole integer attribute as an integer", () => {
    assert.equal(view.body.count, 8);
    assert.match(view.text, /"count":8[,}]/);
  });

  console.log(JSON.stringify({ proof: "database-decode", passed: scenarios.length, scenarios }, null, 2));
} finally {
  await runtime.dispose();
}
