// Adversarial database/query proof: SQL and JSON-path injection through
// filters, sorts, selects, joins and groupBy; cursor forgery and keyset
// skipping; permission bypass through joins, aggregates and relationships;
// tenant escape through the project header, collection IDs and a data
// attribute named `project_id`; schema writes with reserved keys, oversized
// enums and bad defaults; attribute/index type confusion; and query-cost
// boundaries (limit/offset, query count and bytes, nesting, OR/IN breadth,
// groupBy/having arity and regex compile bounds).
//
// Usage:
//   node crates/fullboard/migration/fixtures/adversarial-query-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>
//
// Prerequisites:
//   * a Worker bundle directory containing `index.js` and `index_bg.wasm`;
//   * a local D1 persistence directory with the bundle's migrations already
//     applied (the campaign runner does this with
//     `wrangler d1 migrations apply PLATFORM --local --persist-to <state>`
//     and passes `<state>/v3`);
//   * Miniflare resolved from `crates/fullboard/worker/package.json`.
//
// The proof seeds only the two projects and their keys through the D1
// binding. Users, sessions, databases, collections, attributes, indexes and
// records are all created through the public HTTP API, so the read path is
// exercised against rows produced by the write path.
//
// Every list assertion compares the exact row IDs. Every rejection asserts
// the exact HTTP status and error type. The two-tenant fixture reuses the
// same database, collection and document IDs in both projects so a missing
// `project_id` predicate cannot hide behind absent rows.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node adversarial-query-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const projectA = "adversarial-a";
const projectB = "adversarial-b";
const keyA = "standard_synthetic_adversarial_a";
const keyB = "standard_synthetic_adversarial_b";
const database = "adv-db";
const docsDatabase = "adv-docs";

const scopes = [
  "databases.read",
  "databases.write",
  "collections.read",
  "collections.write",
  "documents.read",
  "documents.write",
  "documentsdb.read",
  "documentsdb.write",
  "documentsdb.collections.read",
  "documentsdb.collections.write",
  "documentsdb.documents.read",
  "documentsdb.documents.write",
  "users.read",
  "users.write",
  "sessions.write",
  "account",
];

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
    queueProducers: { EVENTS: "adversarial-events" },
    queueConsumers: { "adversarial-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-adversarial-key" },
  }),
);

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
// The fourth argument is the query alias (join, aggregate), as in
// database-relation-join-proof.mjs. Spreading a string here would add index
// keys instead of `alias`, so the alias must be named explicitly.
const q = (method, attribute = "", values = [], alias) => ({
  method,
  attribute,
  ...(alias === undefined ? {} : { alias }),
  values,
});

/**
 * Dispatch one API request. `query` is an array of query wires (objects or
 * pre-encoded strings); `params` appends raw query-string parameters such as
 * `search` or `total`.
 */
async function request(method, path, options = {}) {
  const {
    project = projectA,
    key = keyA,
    cookie,
    json,
    query,
    params,
    status = 200,
  } = options;
  const headers = { "x-appwrite-project": project };
  if (cookie) {
    headers.cookie = cookie;
  } else if (key) {
    headers["x-appwrite-key"] = key;
  }
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  let target = "http://127.0.0.1/v1" + path;
  const search = new URLSearchParams();
  for (const entry of query ?? []) {
    search.append("queries[]", typeof entry === "string" ? entry : JSON.stringify(entry));
  }
  for (const [name, value] of params ?? []) {
    search.append(name, value);
  }
  if ([...search].length > 0) {
    target += "?" + search.toString();
  }
  const response = await runtime.dispatchFetch(target, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

const ids = (body) => body.documents.map((row) => row.$id);

function list(collectionId, queries, options = {}) {
  const { databaseId = database, namespace = "databases", ...rest } = options;
  return request("GET", `/${namespace}/${databaseId}/collections/${collectionId}/documents`, {
    query: queries,
    ...rest,
  });
}

async function createRecord(collectionId, documentId, data, options = {}) {
  const {
    project = projectA,
    key = keyA,
    databaseId = database,
    namespace = "databases",
    permissions = [],
    status = 201,
  } = options;
  return request("POST", `/${namespace}/${databaseId}/collections/${collectionId}/documents`, {
    project,
    key,
    status,
    json: { documentId, data, permissions },
  });
}

async function createCollection(collectionId, options = {}) {
  const {
    project = projectA,
    key = keyA,
    databaseId = database,
    attributes = [],
    indexes = [],
    permissions = [],
    documentSecurity = true,
  } = options;
  await request("POST", `/databases/${databaseId}/collections`, {
    project,
    key,
    status: 201,
    json: { collectionId, name: collectionId, documentSecurity, permissions, attributes, indexes },
  });
}

const attribute = (collectionId, type, json, options = {}) =>
  request("POST", `/databases/${database}/collections/${collectionId}/attributes/${type}`, {
    json,
    ...options,
  });

const index = (collectionId, json, options = {}) =>
  request("POST", `/databases/${database}/collections/${collectionId}/indexes`, { json, ...options });

function assertNoLeak(body, ...markers) {
  const serialized = JSON.stringify(body);
  for (const marker of markers) {
    assert.ok(!serialized.includes(marker), `response leaked ${marker}: ${serialized.slice(0, 300)}`);
  }
}

/** A chain of `or` nodes: `leaf OR (leaf OR (leaf ...))`. */
function nestedOr(depth) {
  let value = q("equal", "name", ["no-such-name"]);
  for (let level = 0; level < depth; level += 1) {
    value = q("or", "", [q("equal", "name", ["alpha"]), value]);
  }
  return value;
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(projectA),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(projectB),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(projectA, sha256(keyA), JSON.stringify(scopes)),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(projectB, sha256(keyB), JSON.stringify(scopes)),
  ]);

  // ---------------------------------------------------------------------
  // Fixture: two projects, a console-less client, and the collections.
  // ---------------------------------------------------------------------
  const user = await request("POST", "/users", {
    status: 201,
    json: { userId: "adv-client", email: "adv-client@example.test", password: "adv-client-password", name: "Adv client" },
  });
  const userId = user.$id;
  // `request` returns the JSON body, so the one session this proof needs is
  // created directly to capture its `set-cookie` header.
  const sessionResponse = await runtime.dispatchFetch("http://127.0.0.1/v1/account/sessions/email", {
    method: "POST",
    headers: {
      "x-appwrite-project": projectA,
      "x-appwrite-key": keyA,
      "content-type": "application/json",
    },
    body: JSON.stringify({ email: "adv-client@example.test", password: "adv-client-password" }),
  });
  assert.equal(sessionResponse.status, 201, "the client session is created");
  const clientCookie = sessionResponse.headers.get("set-cookie")?.split(";")[0];
  assert.ok(clientCookie, "a session cookie is required for the permission half");
  const client = { cookie: clientCookie };

  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: "Alpha" } });

  await createCollection("pager", {
    attributes: [
      { key: "name", type: "string", size: 64 },
      { key: "rank", type: "integer" },
    ],
  });
  await createCollection("patterns", {
    attributes: [
      { key: "value", type: "string", size: 128 },
      { key: "tags", type: "string", size: 24, array: true },
      { key: "location", type: "point" },
      { key: "active", type: "boolean" },
    ],
    indexes: [{ key: "fts-value", type: "fulltext", attributes: ["value"] }],
  });
  await createCollection("owned", {
    attributes: [
      { key: "owner", type: "string", size: 36 },
      { key: "amount", type: "integer" },
      { key: "label", type: "string", size: 64 },
    ],
  });
  await createCollection("reserved", {
    attributes: [{ key: "name", type: "string", size: 64 }],
  });
  await createCollection("parents", {
    attributes: [{ key: "title", type: "string", size: 64 }],
    permissions: [`read("user:${userId}")`],
  });
  await createCollection("children", {
    attributes: [{ key: "title", type: "string", size: 64 }],
  });
  await createCollection("tenant-body", {
    attributes: [
      { key: "project_id", type: "string", size: 36 },
      { key: "marker", type: "string", size: 64 },
    ],
  });
  await request("POST", `/databases/${database}/collections/parents/attributes/relationship`, {
    status: 202,
    json: {
      relatedCollectionId: "children",
      type: "oneToMany",
      twoWay: true,
      key: "items",
      twoWayKey: "owner",
      onDelete: "cascade",
    },
  });

  for (const [documentId, name, rank] of [
    ["p1", "alpha", 1],
    ["p2", "beta", 1],
    ["p3", "beta", 2],
    ["p4", "gamma", null],
    ["p5", "alpha", 2],
    ["p6", "delta", 3],
  ]) {
    await createRecord("pager", documentId, { name, rank });
  }
  for (const [documentId, value, tags, location, active] of [
    ["pat1", "100% cotton", ["x", "y"], [1, 1], true],
    ["pat2", "100X cotton", ["x"], [2, 2], false],
    ["pat3", "a_b", ["z"], undefined, true],
    ["pat4", "axb", [], undefined, false],
  ]) {
    await createRecord("patterns", documentId, {
      value,
      tags,
      ...(location ? { location } : {}),
      active,
    });
  }
  await createRecord("owned", "o1", { owner: "client", amount: 100, label: "CLIENT-OWNED" }, {
    permissions: [`read("user:${userId}")`],
  });
  await createRecord("owned", "o2", { owner: "hidden", amount: 999, label: "HIDDEN-OWNED" }, {
    permissions: [`read("user:someone-else")`],
  });
  await createRecord("parents", "p1", { title: "parent one" });
  await createRecord("parents", "p2", { title: "parent two" });
  await createRecord("children", "c1", { owner: "p1", title: "visible-child" }, {
    permissions: [`read("user:${userId}")`],
  });
  await createRecord("children", "c2", { owner: "p1", title: "HIDDEN-CHILD" }, {
    permissions: [`read("user:someone-else")`],
  });
  await createRecord("children", "c3", { owner: "p2", title: "hidden-only" }, {
    permissions: [`read("user:someone-else")`],
  });
  await createRecord("tenant-body", "t1", { project_id: "tenant-b", marker: "A-TENANT-MARKER" });

  // Project B reuses the same database and collection IDs.
  await request("POST", "/databases", {
    project: projectB,
    key: keyB,
    status: 201,
    json: { databaseId: database, name: "Beta" },
  });
  await createCollection("pager", {
    project: projectB,
    key: keyB,
    attributes: [
      { key: "name", type: "string", size: 64 },
      { key: "rank", type: "integer" },
    ],
  });
  await createRecord("pager", "p1", { name: "B-PAGER-MARKER", rank: 99 }, { project: projectB, key: keyB });
  await createRecord("pager", "b-pager-1", { name: "B-ONLY-PAGER", rank: 100 }, { project: projectB, key: keyB });
  await createCollection("tenant-body", {
    project: projectB,
    key: keyB,
    attributes: [
      { key: "project_id", type: "string", size: 36 },
      { key: "marker", type: "string", size: 64 },
    ],
  });
  await createRecord("tenant-body", "t1", { project_id: "tenant-b", marker: "B-TENANT-MARKER" }, {
    project: projectB,
    key: keyB,
  });
  await request("POST", "/databases", {
    project: projectB,
    key: keyB,
    status: 201,
    json: { databaseId: "b-only-db", name: "Beta only" },
  });
  await createCollection("b-only-items", { project: projectB, key: keyB, databaseId: "b-only-db" });

  // A DocumentsDB collection holds schemaless records under `metadata`.
  await request("POST", "/documentsdb", { status: 201, json: { databaseId: docsDatabase, name: "Docs" } });
  await request("POST", `/documentsdb/${docsDatabase}/collections`, {
    status: 201,
    json: { collectionId: "pages", name: "pages", documentSecurity: true, permissions: [] },
  });
  await createRecord("pages", "d1", { metadata: { a: "needle", "a-b": "dash" }, title: "doc one" }, {
    namespace: "documentsdb",
    databaseId: docsDatabase,
  });
  await createRecord("pages", "d2", { metadata: { a: "haystack" }, title: "doc two" }, {
    namespace: "documentsdb",
    databaseId: docsDatabase,
  });

  // ---------------------------------------------------------------------
  // A. Injection through filters and values.
  // ---------------------------------------------------------------------
  let page = await list("pager", [q("equal", "name", ["alpha' OR '1'='1"])]);
  assert.deepEqual(ids(page), [], "a filter value containing SQL is bound, not concatenated");
  page = await list("pager", [q("equal", "$id", ["p1' OR '1'='1"])]);
  assert.deepEqual(ids(page), [], "a $id filter value is bound as JSON");
  page = await list("pager", [q("equal", "name", ["alpha"]), q("equal", "name", ["' OR 1=1 --"])]);
  assert.deepEqual(ids(page), [], "a second payload value cannot widen the predicate");

  let rejection = await list("pager", [q("equal", "name' OR '1'='1", ["alpha"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "a filter attribute is not an SQL identifier");
  rejection = await list("pager", [q("equal", "name\") OR 1=1 --", ["alpha"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("pager", [q("equal", "$id; DROP TABLE platform_data_records", ["p1"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");

  const single = await request("GET", `/databases/${database}/collections/pager/documents/p1`, {
    query: [q("equal", "name", ["alpha' OR '1'='1"])],
    status: 404,
  });
  assert.equal(single.type, "document_not_found", "a single-record filter also binds values");

  // Sorts only accept catalog fields.
  rejection = await list("pager", [q("orderAsc", "name DESC")], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("pager", [q("orderAsc", "name; DROP TABLE platform_data_records")], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("pager", [q("orderDesc", "json_extract(response, '$')")], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  page = await list("pager", [q("orderAsc", "$id")]);
  assert.equal(page.total, 6, "the internal $id order remains valid");

  // Selects name schema keys, never SQL fragments.
  rejection = await list("patterns", [q("select", "", ["value; DROP TABLE platform_data_records"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("patterns", [q("select", "", ['value"'])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("patterns", [q("select", "", ["tags.*"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "a wildcard needs a relationship attribute");
  rejection = await list("patterns", [q("select", "", ["value", "missing"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  const selected = await list("patterns", [q("select", "", ["value"])]);
  assert.deepEqual(ids(selected), ["pat1", "pat2", "pat3", "pat4"]);
  assert.ok(selected.documents.every((row) => row.value !== undefined && row.tags === undefined));

  // Joins validate the collection, the alias and both ON attributes.
  rejection = await list(
    "parents",
    [q("join", 'children" OR 1=1 --', [q("on", "", ["$id", "=", "owner"])], "kids")],
    { status: 400 },
  );
  assert.equal(rejection.type, "general_query_invalid", "a join collection is an identifier");
  rejection = await list(
    "parents",
    [q("join", "children", [q("on", "", ["$id", "=", "owner"])], 'kids" OR 1=1 --')],
    { status: 400 },
  );
  assert.equal(rejection.type, "general_query_invalid", "a join alias is not SQL text");
  rejection = await list(
    "parents",
    [q("join", "children", [q("on", "", ['owner" OR 1=1 --', "=", "$id"])], "kids")],
    { status: 501 },
  );
  assert.equal(rejection.type, "general_query_unsupported", "an invalid ON attribute is refused");
  rejection = await list(
    "parents",
    [q("join", "children", [q("on", "", ["$id", "!=", "owner"])], "kids")],
    { status: 501 },
  );
  assert.equal(rejection.type, "general_query_unsupported", "only an equality ON is evaluated");
  rejection = await list("parents", [q("join", "ghost", [q("on", "", ["$id", "=", "owner"])], "kids")], {
    status: 404,
  });
  assert.equal(rejection.type, "collection_not_found", "a join to a missing collection is a 404");
  rejection = await list(
    "parents",
    [q("join", "b-only-items", [q("on", "", ["$id", "=", "owner"])], "kids")],
    { status: 404 },
  );
  assert.equal(rejection.type, "collection_not_found", "a join cannot reach another tenant's collection");
  rejection = await request("GET", "/databases", {
    query: [q("join", "pager", [q("on", "", ["$id", "=", "$id"])], "self")],
    status: 400,
  });
  assert.equal(rejection.type, "general_query_invalid", "join is record-list only");

  // groupBy and having attributes are schema keys.
  rejection = await list("patterns", [q("groupBy", "", ['value") UNION SELECT 1 --'])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("patterns", [q("count", "*", [], "rows"), q("having", "", [
    q("greaterThan", 'rows" OR 1=1 --', [0]),
  ])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  rejection = await list("patterns", [q("count", "*", [], "rows"), q("having", "", [
    q("greaterThan", "missing", [0]),
  ])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "having must name an aggregate or group");

  // ---------------------------------------------------------------------
  // B. Cursor forgery and keyset skipping.
  // ---------------------------------------------------------------------
  page = await list("pager", [q("orderAsc", "name"), q("limit", "", [2])]);
  assert.deepEqual(ids(page), ["p1", "p5"], "alpha rows order by $sequence");
  assert.equal(page.total, 6);
  let next = await list("pager", [q("orderAsc", "name"), q("limit", "", [2]), q("cursorAfter", "", ["p5"])]);
  assert.deepEqual(ids(next), ["p2", "p3"], "cursorAfter continues without skipping");
  let before = await list("pager", [q("orderAsc", "name"), q("limit", "", [2]), q("cursorBefore", "", ["p2"])]);
  assert.deepEqual(ids(before), ["p1", "p5"], "cursorBefore reverses and un-reverses the page");

  // A forged Document cursor may carry any extra fields: only `$id` is read.
  const documentCursor = await list("pager", [
    q("orderAsc", "name"),
    q("limit", "", [2]),
    q("cursorAfter", "", [{ $id: "p5", $sequence: 999, $permissions: ['read("any")'] }]),
  ]);
  assert.deepEqual(ids(documentCursor), ["p2", "p3"], "a forged $sequence in the cursor is ignored");

  // A cursor outside the current filter keeps the keyset boundary.
  const outsideFilter = await list("pager", [
    q("equal", "name", ["beta"]),
    q("orderAsc", "name"),
    q("limit", "", [2]),
    q("cursorAfter", "", ["p1"]),
  ]);
  assert.deepEqual(ids(outsideFilter), ["p2", "p3"], "the cursor lookup is not filtered by the page predicates");

  // Offset applies after the cursor gate.
  const cursorOffset = await list("pager", [
    q("orderAsc", "name"),
    q("limit", "", [2]),
    q("offset", "", [1]),
    q("cursorAfter", "", ["p5"]),
  ]);
  assert.deepEqual(ids(cursorOffset), ["p3", "p6"], "offset after the cursor gate");

  const rankCursor = await list("pager", [
    q("orderAsc", "rank"),
    q("limit", "", [2]),
    q("cursorAfter", "", ["p1"]),
  ]);
  assert.deepEqual(ids(rankCursor), ["p2", "p3"], "an integer keyset pages on ties");

  let cursorError = await list("pager", [q("cursorAfter", "", ["pb1"])], { status: 400 });
  assert.equal(cursorError.type, "general_cursor_not_found", "a foreign-project cursor is not found");
  cursorError = await list("pager", [q("cursorAfter", "", ["pat1"])], { status: 400 });
  assert.equal(cursorError.type, "general_cursor_not_found", "a sibling collection cursor is not found");
  cursorError = await list("pager", [q("orderAsc", "rank"), q("cursorAfter", "", ["p4"])], { status: 400 });
  assert.equal(cursorError.type, "database_query_order_null", "a null order value cannot anchor a cursor");

  for (const values of [[], [123], ["p1", "p2"], [""], ["p 1"], [{ id: "p1" }], [null]]) {
    const malformed = await list("pager", [q("cursorAfter", "", values)], { status: 400 });
    assert.equal(malformed.type, "general_query_invalid", `cursor shape ${JSON.stringify(values)}`);
  }
  const randomCursor = await list("pager", [
    q("orderRandom"),
    q("limit", "", [2]),
    q("cursorAfter", "", ["p1"]),
  ]);
  assert.equal(randomCursor.documents.length, 2, "a random order drops the cursor instead of rejecting");

  rejection = await request("GET", `/databases/${database}/collections/pager/documents/p1`, {
    query: [q("cursorAfter", "", ["p2"])],
    status: 501,
  });
  assert.equal(rejection.type, "general_query_unsupported", "a single record read rejects a cursor");
  rejection = await request("GET", `/databases/${database}/collections/pager/documents/p1`, {
    query: [q("offset", "", [1])],
    status: 501,
  });
  assert.equal(rejection.type, "general_query_unsupported", "a single record read rejects an offset");

  // ---------------------------------------------------------------------
  // C. Permission bypass through joins, aggregates and relationships.
  // ---------------------------------------------------------------------
  const clientOwned = await list("owned", [], client);
  assert.deepEqual(ids(clientOwned), ["o1"], "a client only lists its readable row");
  assert.equal(clientOwned.total, 1);
  assertNoLeak(clientOwned, "HIDDEN-OWNED", "999");
  const keyOwned = await list("owned");
  assert.deepEqual(ids(keyOwned), ["o1", "o2"], "a project key sees both rows");
  assert.equal(keyOwned.total, 2);

  const hiddenCursor = await list("owned", [q("cursorAfter", "", ["o2"])], { ...client, status: 400 });
  assert.equal(hiddenCursor.type, "general_cursor_not_found", "a hidden row cannot anchor a client cursor");
  const keyHiddenCursor = await list("owned", [q("cursorAfter", "", ["o2"])]);
  assert.deepEqual(ids(keyHiddenCursor), [], "the same cursor is valid for the key and ends the page");

  let aggregate = await list("owned", [q("count", "*", [], "rows")], client);
  assert.equal(aggregate.documents[0].rows, 1, "count respects the caller ACL");
  aggregate = await list("owned", [q("sum", "amount", [], "sum")], client);
  assert.equal(aggregate.documents[0].sum, 100, "sum does not include a hidden row");
  aggregate = await list("owned", [q("count", "*", [], "rows"), q("groupBy", "", ["owner"])], client);
  assert.deepEqual(aggregate.documents, [{ owner: "client", rows: 1 }], "groupBy exposes only visible groups");
  aggregate = await list("owned", [q("select", "", ["owner"]), q("distinct")], client);
  assert.deepEqual(aggregate.documents, [{ owner: "client" }], "distinct is scoped by the caller ACL");

  aggregate = await list("owned", [q("count", "*", [], "rows")]);
  assert.equal(aggregate.documents[0].rows, 2, "the key aggregates both rows");
  aggregate = await list("owned", [q("sum", "amount", [], "sum")]);
  assert.equal(aggregate.documents[0].sum, 1099);
  aggregate = await list("owned", [q("count", "*", [], "rows"), q("groupBy", "", ["owner"])]);
  assert.deepEqual(
    aggregate.documents.sort((left, right) => left.owner.localeCompare(right.owner)),
    [{ owner: "client", rows: 1 }, { owner: "hidden", rows: 1 }],
  );

  const clientJoin = await list(
    "parents",
    [q("join", "children", [q("on", "", ["$id", "=", "owner"])], "kids")],
    client,
  );
  assert.deepEqual(ids(clientJoin), ["p1"], "a parent without a readable child disappears");
  assert.equal(clientJoin.total, 1);
  const keyJoin = await list("parents", [
    q("join", "children", [q("on", "", ["$id", "=", "owner"])], "kids"),
  ]);
  assert.deepEqual(ids(keyJoin), ["p1", "p2"], "the key keeps both parents");

  const clientJoinCount = await list(
    "parents",
    [q("count", "*", [], "rows"), q("join", "children", [q("on", "", ["$id", "=", "owner"])], "kids")],
    client,
  );
  assert.equal(clientJoinCount.documents[0].rows, 1, "an aggregate over a join respects the child ACL");

  const clientExpanded = await list("parents", [q("select", "", ["items.*"])], client);
  assert.deepEqual(ids(clientExpanded), ["p1", "p2"]);
  assert.deepEqual(clientExpanded.documents[0].items.map((row) => row.$id), ["c1"], "only readable children expand");
  assert.deepEqual(clientExpanded.documents[1].items, []);
  assertNoLeak(clientExpanded, "HIDDEN-CHILD", "hidden-only");
  const keyExpanded = await list("parents", [q("select", "", ["items.*"])]);
  assert.deepEqual(keyExpanded.documents[0].items.map((row) => row.$id), ["c1", "c2"]);
  assert.deepEqual(keyExpanded.documents[1].items.map((row) => row.$id), ["c3"]);

  await list("parents", [q("equal", "items", ["x"])], { status: 501 });
  rejection = await list("patterns", [q("groupBy", "", ["tags"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "arrays are not group keys");
  rejection = await list("patterns", [q("groupBy", "", ["location"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "spatial attributes are not group keys");

  // ---------------------------------------------------------------------
  // D. Tenant escape.
  // ---------------------------------------------------------------------
  let foreign = await request("GET", "/databases", { project: projectB, key: keyA, status: 401 });
  assert.equal(foreign.type, "user_unauthorized", "a project key cannot name another tenant");
  foreign = await request("GET", `/databases/${database}/collections/pager/documents`, {
    project: projectB,
    key: keyA,
    status: 401,
  });
  assert.equal(foreign.type, "user_unauthorized");

  const tenantA = await list("pager");
  assert.deepEqual(ids(tenantA), ["p1", "p2", "p3", "p4", "p5", "p6"]);
  assert.equal(tenantA.total, 6, "the same collection ID in tenant B does not add rows");
  assertNoLeak(tenantA, "B-PAGER-MARKER", "B-ONLY-PAGER");
  const tenantAPage = await request("GET", `/databases/${database}/collections/pager/documents/p1`);
  assert.equal(tenantAPage.name, "alpha", "the same document ID resolves in the caller's tenant");
  const tenantB = await list("pager", [], { project: projectB, key: keyB });
  assert.equal(tenantB.total, 2);
  assert.equal((await list("pager", [], { project: projectB, key: keyB })).documents[0].name, "B-PAGER-MARKER");

  foreign = await request("GET", "/databases/b-only-db", { status: 404 });
  assert.equal(foreign.type, "database_not_found", "a tenant B database is invisible in tenant A");
  foreign = await list("b-only-items", [], { status: 404 });
  assert.equal(foreign.type, "collection_not_found", "a tenant B collection is invisible in tenant A");
  foreign = await request("GET", `/databases/${database}/collections/pager/documents/b-pager-1`, { status: 404 });
  assert.equal(foreign.type, "document_not_found", "a tenant B document ID is a 404, not a row");
  const foreignFilter = await list("pager", [q("equal", "$id", ["b-pager-1"])]);
  assert.deepEqual(ids(foreignFilter), [], "a $id filter never crosses the project predicate");

  const tenantCount = await list("pager", [q("count", "*", [], "rows")]);
  assert.equal(tenantCount.documents[0].rows, 6, "aggregates are project-scoped");
  const tenantFilter = await list("tenant-body", [q("equal", "project_id", ["tenant-b"])]);
  assert.deepEqual(ids(tenantFilter), ["t1"], "a declared project_id attribute is row data, not SQL");
  assert.equal(tenantFilter.total, 1);
  assertNoLeak(tenantFilter, "B-TENANT-MARKER");
  const tenantAttributeCount = await list("tenant-body", [q("count", "*", [], "rows")]);
  assert.equal(tenantAttributeCount.documents[0].rows, 1);

  const undeclaredTenant = await createRecord("pager", "tenant-leak", { project_id: "tenant-b" }, {
    status: 400,
  });
  assert.equal(undeclaredTenant.type, "document_invalid_structure", "an undeclared tenant key is not writable");
  assert.equal((await list("pager", [q("equal", "$id", ["tenant-leak"])])).total, 0);

  const reserved = await createRecord("reserved", "reserved-data", {
    name: "reserved",
    $id: "other-id",
    $tenant: "tenant-b",
    $collection: "other",
    $permissions: ['read("any")'],
    $sequence: 999,
  });
  assert.equal(reserved.$id, "reserved-data", "the route document ID wins over data.$id");
  assert.deepEqual(reserved.$permissions, [], "data.$permissions cannot grant access");
  assert.equal("$tenant" in reserved, false);
  assert.equal("$collection" in reserved, false);
  assert.notEqual(reserved.$sequence, 999, "data.$sequence is stripped");
  assert.equal((await list("reserved", [q("equal", "$id", ["other-id"])])).total, 0);

  // ---------------------------------------------------------------------
  // E. Schema writes: reserved keys, enums, defaults, type confusion.
  // ---------------------------------------------------------------------
  for (const key of ["$id", "$tenant", "has space", 'quote"key', "a".repeat(37), "dollar$key"]) {
    const rejected = await attribute("pager", "string", { key, size: 16, required: false }, { status: 400 });
    assert.equal(rejected.type, "general_argument_invalid", `attribute key ${key}`);
  }
  let schemaRejection = await attribute("pager", "string", { key: "no-required", size: 16 }, { status: 400 });
  assert.equal(schemaRejection.type, "general_argument_invalid", "the dedicated route requires a boolean required");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "required-default", size: 16, required: true, default: "x" },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "array-default", size: 16, array: true, default: ["x"], required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "wrong-default", size: 16, default: 5, required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute("pager", "string", { key: "zero-size", size: 0, required: false }, {
    status: 400,
  });
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "huge-size", size: 1073741825, required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "signed-string", size: 16, signed: true, required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "pager",
    "string",
    { key: "min-string", size: 16, min: 1, required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute("patterns", "point", { key: "point-array", array: true, required: false }, {
    status: 400,
  });
  assert.equal(schemaRejection.type, "general_argument_invalid");

  for (const [key, elements, extra] of [
    ["enum-long", ["a".repeat(37)], {}],
    ["enum-empty", [], {}],
    ["enum-default", ["on", "off"], { default: "maybe" }],
    ["enum-many", Array.from({ length: 101 }, (_, position) => `e${position}`), {}],
    ["enum-not-array", "on", {}],
  ]) {
    const rejected = await attribute("patterns", "enum", { key, elements, required: false, ...extra }, { status: 400 });
    assert.equal(rejected.type, "general_argument_invalid", `enum ${key}`);
  }
  schemaRejection = await attribute("patterns", "email", { key: "mail-bad", default: "not-an-email", required: false }, {
    status: 400,
  });
  assert.equal(schemaRejection.type, "general_argument_invalid");
  schemaRejection = await attribute(
    "patterns",
    "datetime",
    { key: "when-bad", default: "not-a-date", required: false },
    { status: 400 },
  );
  assert.equal(schemaRejection.type, "general_argument_invalid");

  // Inline collection validation is atomic: a rejected body creates nothing.
  const inlineBody = (collectionId, attributes, indexes = []) => ({
    collectionId,
    name: collectionId,
    documentSecurity: true,
    permissions: [],
    attributes,
    indexes,
  });
  for (const [collectionId, body, type] of [
    ["bad-type-collection", inlineBody("bad-type-collection", [{ key: "x", type: "nonsense" }]), "general_argument_invalid"],
    [
      "bad-relationship-collection",
      inlineBody("bad-relationship-collection", [{ key: "rel", type: "relationship" }]),
      "general_argument_invalid",
    ],
    [
      "bad-duplicate-attribute",
      inlineBody("bad-duplicate-attribute", [
        { key: "x", type: "string", size: 10 },
        { key: "x", type: "integer" },
      ]),
      "general_argument_invalid",
    ],
    [
      "bad-duplicate-index",
      inlineBody(
        "bad-duplicate-index",
        [{ key: "x", type: "string", size: 10 }],
        [
          { key: "dup", type: "key", attributes: ["x"] },
          { key: "dup", type: "key", attributes: ["x"] },
        ],
      ),
      "general_argument_invalid",
    ],
    [
      "bad-inline-fulltext",
      inlineBody(
        "bad-inline-fulltext",
        [{ key: "n", type: "integer" }],
        [{ key: "bad", type: "fulltext", attributes: ["n"] }],
      ),
      "index_invalid",
    ],
    [
      "bad-inline-unknown",
      inlineBody(
        "bad-inline-unknown",
        [{ key: "x", type: "string", size: 10 }],
        [{ key: "bad", type: "key", attributes: ["ghost"] }],
      ),
      "index_invalid",
    ],
  ]) {
    const rejected = await request("POST", `/databases/${database}/collections`, { status: 400, json: body });
    assert.equal(rejected.type, type, collectionId);
    const absent = await request("GET", `/databases/${database}/collections/${collectionId}`, { status: 404 });
    assert.equal(absent.type, "collection_not_found", `${collectionId} must not be partially created`);
  }

  for (const [body, type] of [
    [{ key: "$id", type: "key", attributes: ["name"] }, "general_argument_invalid"],
    [{ key: "bad-fts", type: "fulltext", attributes: ["rank"] }, "index_invalid"],
    [{ key: "bad-spatial", type: "spatial", attributes: ["name"] }, "index_invalid"],
    [{ key: "bad-unknown", type: "key", attributes: ["ghost"] }, "attribute_unknown"],
    // `lengths` is `ArrayList(Nullable(Integer))`; a shorter list is valid and
    // padded with null (Indexes/Create.php:179-181), a non-integer is not.
    [{ key: "bad-lengths", type: "key", attributes: ["name", "rank"], lengths: ["four"] }, "general_argument_invalid"],
    [{ key: "bad-orders", type: "key", attributes: ["name"], orders: ["SIDEWAYS"] }, "general_argument_invalid"],
    [{ key: "bad-dupe", type: "key", attributes: ["name", "name"] }, "index_invalid"],
  ]) {
    const rejected = await index("pager", body, { status: 400 });
    assert.equal(rejected.type, type, `index ${body.key}`);
  }
  const arrayIndex = await index("patterns", { key: "bad-array", type: "key", attributes: ["tags"] }, { status: 400 });
  assert.equal(arrayIndex.type, "index_invalid", "an array attribute cannot back a key index");

  // ---------------------------------------------------------------------
  // F. Query cost boundaries.
  // ---------------------------------------------------------------------
  for (const values of [[0], [-1], [2147483648]]) {
    const rejected = await list("pager", [q("limit", "", values)], { status: 400 });
    assert.equal(rejected.type, "general_query_invalid", `limit ${values[0]}`);
  }
  rejection = await list("pager", [q("limit", "", [5001])], { status: 501 });
  assert.equal(rejection.type, "general_query_unsupported", "a limit above the supported cap is not a 400");
  for (const values of [[-1], [2147483648]]) {
    const rejected = await list("pager", [q("offset", "", values)], { status: 400 });
    assert.equal(rejected.type, "general_query_invalid", `offset ${values[0]}`);
  }
  const deepOffset = await list("pager", [q("offset", "", [1000000])]);
  assert.deepEqual(ids(deepOffset), [], "a huge but valid offset returns an empty page");
  assert.equal(deepOffset.total, 6, "the count ignores the offset");

  // The record read binds five fixed values (project, database, collection,
// permissions, privilege). `bind_values` refuses a 98th slot, so 92
// single-value filters fit and the 93rd is reported as unsupported.
  const accepted = Array.from({ length: 92 }, (_, position) => q("equal", "rank", [position]));
  const acceptedPage = await list("pager", accepted);
  assert.equal(acceptedPage.total, 0, "92 ANDed filters fit the parameter budget");
  const parameterBound = Array.from({ length: 93 }, (_, position) => q("equal", "rank", [position]));
  rejection = await list("pager", parameterBound, { status: 501 });
  assert.equal(rejection.type, "general_query_unsupported", "the 98th bind slot is refused before D1 sees it");
  const tooMany = Array.from({ length: 101 }, (_, position) => q("equal", "rank", [position]));
  rejection = await list("pager", tooMany, { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "101 queries hit the query-count bound");
  rejection = await list("pager", [q("equal", "name", ["x".repeat(5000)])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "a query value above 4096 bytes is rejected");
  rejection = await list(
    "pager",
    [q("equal", "name", Array.from({ length: 101 }, (_, position) => `name-${position}`))],
    { status: 400 },
  );
  assert.equal(rejection.type, "general_query_invalid", "an IN list above 100 values is rejected");

  page = await list("pager", [nestedOr(12)]);
  assert.deepEqual(ids(page), ["p1", "p5"], "12 nested OR levels are accepted");
  rejection = await list("pager", [nestedOr(13)], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "13 nested OR levels hit the depth bound");
  const breadth = await list(
    "pager",
    [q("or", "", Array.from({ length: 40 }, (_, position) => q("equal", "name", [`none-${position}`])))],
  );
  assert.deepEqual(ids(breadth), [], "a 40-leaf OR is accepted and matches nothing");
  rejection = await list("patterns", [q("groupBy", "", Array(17).fill("value"))], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "groupBy is capped at 16 expressions");
  rejection = await list(
    "patterns",
    [q("count", "*", [], "rows"), q("having", "", Array(33).fill(q("greaterThan", "rows", [0])))],
    { status: 400 },
  );
  assert.equal(rejection.type, "general_query_invalid", "having is capped at 32 conditions");

  rejection = await list("patterns", [q("regex", "value", ["(?=abc)"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "look-around is refused");
  rejection = await list("patterns", [q("regex", "value", ["(a)\\1"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "backreferences are refused");
  rejection = await list("patterns", [q("regex", "value", ["a{1001}"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "a repetition above 1000 is refused");
  rejection = await list("patterns", [q("regex", "value", ["x".repeat(1025)])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "a pattern above 1024 characters is refused");
  rejection = await list(
    "patterns",
    [q("or", "", [q("regex", "value", ["^100"]), q("equal", "value", ["axb"])])],
    { status: 501 },
  );
  assert.equal(rejection.type, "general_query_unsupported", "a nested regex has no SQL form");

  // ---------------------------------------------------------------------
  // G. LIKE-like `contains` is literal, and regex runs in the Worker.
  // ---------------------------------------------------------------------
  let contains = await list("patterns", [q("contains", "value", ["%"])]);
  assert.deepEqual(ids(contains), ["pat1"], "contains treats % literally");
  contains = await list("patterns", [q("contains", "value", ["_"])]);
  assert.deepEqual(ids(contains), ["pat3"], "contains treats _ literally");
  contains = await list("patterns", [q("contains", "value", ["100%"])]);
  assert.deepEqual(ids(contains), ["pat1"]);
  contains = await list("patterns", [q("containsAny", "value", ["cotton", "axb"])]);
  assert.deepEqual(ids(contains).sort(), ["pat1", "pat2", "pat4"]);
  contains = await list("patterns", [q("containsAll", "value", ["100%", "cotton"])]);
  assert.deepEqual(ids(contains), ["pat1"]);
  contains = await list("patterns", [q("notContains", "value", ["cotton"])]);
  assert.deepEqual(ids(contains).sort(), ["pat3", "pat4"]);
  contains = await list("patterns", [q("startsWith", "value", ["100X"])]);
  assert.deepEqual(ids(contains), ["pat2"]);
  contains = await list("patterns", [q("endsWith", "value", ["cotton"])]);
  assert.deepEqual(ids(contains).sort(), ["pat1", "pat2"]);

  let regex = await list("patterns", [q("regex", "value", ["^100%"])]);
  assert.deepEqual(ids(regex), ["pat1"], "regex percent is a literal");
  regex = await list("patterns", [q("regex", "value", ["(?i)COTTON"])]);
  assert.deepEqual(ids(regex).sort(), ["pat1", "pat2"], "a leading (?i) folds case");
  regex = await list("patterns", [q("regex", "value", ["a_b$"])]);
  assert.deepEqual(ids(regex), ["pat3"]);
  rejection = await list("patterns", [q("regex", "active", ["true"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "regex only applies to text");

  // FTS expression injection is tokenized and bound.
  let search = await list("patterns", [q("search", "value", ["cotton"])]);
  assert.deepEqual(ids(search).sort(), ["pat1", "pat2"]);
  search = await list("patterns", [q("notSearch", "value", ["cotton"])]);
  assert.deepEqual(ids(search).sort(), ["pat3", "pat4"]);
  search = await list("patterns", [q("search", "value", ['"100% cotton"'])]);
  assert.deepEqual(ids(search), ["pat1"], "an exact FTS phrase drops the punctuation");
  search = await list("patterns", [q("search", "value", ["zzz OR qqq"])]);
  assert.deepEqual(ids(search), [], "FTS operators in a term are quoted, not evaluated");
  rejection = await list("patterns", [q("search", "owner", ["x"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "search needs a declared fulltext attribute");
  rejection = await list("patterns", [q("search", "value", ["cotton", "silk"])], { status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "search takes exactly one term");
  rejection = await list("patterns", [], { params: [["search", "cotton"]], status: 501 });
  assert.equal(rejection.type, "general_query_unsupported", "top-level search is not a record list parameter");

  // Catalog search binds its tokens too.
  let databases = await request("GET", "/databases", { params: [["search", "%"]] });
  assert.equal(databases.total, 0, "a bare % finds nothing instead of every row");
  databases = await request("GET", "/databases", { params: [["search", "_"]] });
  assert.equal(databases.total, 0);
  databases = await request("GET", "/databases", { params: [["search", "zzz OR qqq"]] });
  assert.equal(databases.total, 0, "SQL text in search is a term, not a predicate");
  rejection = await request("GET", "/databases", { params: [["search", "a".repeat(257)]], status: 400 });
  assert.equal(rejection.type, "general_query_invalid", "search terms are capped at 256 characters");

  // ---------------------------------------------------------------------
  // H. Type confusion at query time.
  // ---------------------------------------------------------------------
  for (const [queries, label] of [
    [[q("equal", "rank", ["1"])], "string on integer"],
    [[q("lessThan", "rank", [1, 2])], "lessThan arity"],
    [[q("between", "rank", [1])], "between arity"],
    [[q("isNull", "rank", [1])], "isNull values"],
    [[q("contains", "rank", ["1"])], "contains on integer"],
    [[q("sum", "value")], "sum on string"],
    [[q("avg", "value")], "avg on string"],
    [[q("min", "active")], "min on boolean"],
    [[q("max", "tags")], "max on array"],
    [[q("min", "location")], "min on spatial"],
    [[q("vectorCosine", "value", [[1]])], "vector on string"],
    [[q("orderAsc", "tags")], "order on array"],
  ]) {
    const rejected = await list("patterns", queries, { status: 400 });
    assert.equal(rejected.type, "general_query_invalid", label);
  }
  rejection = await list("patterns", [q("orderAsc", "location")], { status: 501 });
  assert.equal(rejection.type, "general_query_unsupported", "order on spatial is unported, not invalid");

  // ---------------------------------------------------------------------
  // I. JSON paths on schemaless DocumentsDB records.
  // ---------------------------------------------------------------------
  const docs = { namespace: "documentsdb", databaseId: docsDatabase };
  let documents = await list("pages", [q("equal", "metadata.a", ["needle"])], docs);
  assert.deepEqual(ids(documents), ["d1"]);
  documents = await list("pages", [q("equal", "metadata.a-b", ["dash"])], docs);
  assert.deepEqual(ids(documents), ["d1"], "a hyphen segment is a valid path segment");
  documents = await list("pages", [q("equal", "metadata.a", ["haystack"])], docs);
  assert.deepEqual(ids(documents), ["d2"]);
  for (const attributePath of [
    'metadata.a"] OR 1=1 --',
    "metadata..a",
    "metadata.a[0]",
    "metadata.",
    `metadata.${"a".repeat(300)}`,
    "metadata.$where",
  ]) {
    const rejected = await list("pages", [q("equal", attributePath, ["needle"])], { ...docs, status: 400 });
    assert.equal(rejected.type, "general_query_invalid", `document path ${attributePath}`);
  }
  documents = await list("pages", [q("select", "", ["metadata.a"])], docs);
  assert.equal(documents.documents[0].metadata.a, "needle");
  assert.equal("title" in documents.documents[0], false, "select keeps only the selected root");
  rejection = await list("pages", [q("select", "", ['metadata.a"'])], { ...docs, status: 400 });
  assert.equal(rejection.type, "general_query_invalid");
  documents = await list("pages", [q("orderAsc", "metadata.a")], docs);
  assert.deepEqual(ids(documents).sort(), ["d1", "d2"]);
  rejection = await list("pages", [q("orderAsc", 'metadata.a"')], { ...docs, status: 400 });
  assert.equal(rejection.type, "general_query_invalid");

  // ---------------------------------------------------------------------
  // J. Aggregate/vector shape guards: cursor, regex, encrypted, single row.
  // ---------------------------------------------------------------------
  rejection = await list("owned", [q("count", "*", [], "rows"), q("cursorAfter", "", ["o1"])], {
    status: 400,
  });
  assert.equal(rejection.type, "general_query_invalid", "an aggregate read rejects a cursor");
  rejection = await list("owned", [q("select", "", ["owner"]), q("distinct"), q("cursorAfter", "", ["o1"])], {
    status: 501,
  });
  assert.equal(rejection.type, "general_query_unsupported", "a distinct read rejects a cursor");
  rejection = await list(
    "patterns",
    [q("count", "*", [], "rows"), q("regex", "value", ["^100"])],
    { status: 501 },
  );
  assert.equal(rejection.type, "general_query_unsupported", "regex cannot post-filter an aggregate");
  rejection = await list("patterns", [q("count", "*", [], "rows"), q("select", "", ["value"])], {
    status: 400,
  });
  assert.equal(rejection.type, "general_query_invalid", "a non-grouped select is invalid");
  rejection = await request("GET", `/databases/${database}/collections/patterns/documents/pat1`, {
    query: [q("count", "*", [], "rows")],
    status: 400,
  });
  assert.equal(rejection.type, "general_query_invalid", "an aggregate applies to a list only");

  // A total of false reports zero without running the count.
  const noTotal = await list("pager", [q("limit", "", [2])], { params: [["total", "false"]] });
  assert.equal(noTotal.total, 0);
  assert.equal(noTotal.documents.length, 2);
  rejection = await list("pager", [], { params: [["total", "yes"]], status: 400 });
  assert.equal(rejection.type, "general_query_invalid");

  // ---------------------------------------------------------------------
  // K. Identifier validation on writes and paths.
  // ---------------------------------------------------------------------
  rejection = await request("POST", "/databases", {
    status: 400,
    json: { databaseId: 'x"; DROP TABLE platform_data_records; --', name: "x" },
  });
  assert.equal(rejection.type, "general_argument_invalid");
  rejection = await request("POST", `/databases/${database}/collections`, {
    status: 400,
    json: { collectionId: 'x" OR 1=1 --', name: "x" },
  });
  assert.equal(rejection.type, "general_argument_invalid");
  rejection = await createRecord("pager", 'x" OR 1=1 --', { name: "x" }, { status: 400 });
  assert.equal(rejection.type, "general_argument_invalid");
  rejection = await request("GET", `/databases/${database}%22`, { status: 400 });
  assert.equal(rejection.type, "general_argument_invalid");

  console.log("adversarial-query-proof: all checks passed");
} finally {
  await runtime.dispose();
}