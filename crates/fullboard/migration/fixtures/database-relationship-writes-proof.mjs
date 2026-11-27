// Relationship write proof: what a relationship write changes and answers, as the
// frozen reference does it.
//
// What it proves, each against the reference (utopia-php/database 10.1.4 inside
// the reference image, and bodies captured from the reference during the A/B
// campaign):
//   * `$updatedAt` follows `Trait/Documents.php` `updateDocument()`: a virtual
//     relationship (`oneToMany` parent, `manyToMany`) whose related ids differ
//     refreshes the parent, the same ids do not; a related row whose stored inverse
//     key is set or cleared is updated, so it is refreshed too, and a `manyToMany`
//     link leaves the related row alone. A committed transaction replays the same
//     rules.
//   * An update answers with the stored relationship keys it was given and, of the
//     others, only a `oneToOne`/`manyToOne` parent key that names a row:
//     `Hook/Relationships.php` `afterDocumentUpdate()` removes an unchanged key
//     unless it is such a related document, and `populateDocuments()` fills the
//     virtual keys again.
//   * A related row the caller cannot read is the empty `Document` the response
//     model writes: the route's database and collection and empty `$sequence`,
//     `$createdAt` and `$updatedAt`.
//   * Relationship values are refused with the reference messages
//     (`updateDocument()`, `relateAttributes()`, Appwrite `validateRelationship()`
//     with `CustomId`, `Structure` with `Text`).
//   * A relationship create answers `processing` (Appwrite's `Attributes/Action.php`
//     queues it), and a read then returns `available`.
//   * A nested document of a staged write has empty `$sequence`, `$createdAt` and
//     `$updatedAt` in the pending view.
//   * An upsert answers with its relationships populated, a read inside a
//     transaction populates the committed row and keeps its unset stored keys as
//     `null` (`TransactionState::getDocument()`), and a staged delete of a row that
//     was deleted meanwhile fails the commit as not found (the body the reference
//     returned for `cascade_tx_r8_commit` in the A/B campaign).
//
// Usage:
//   rm -rf /tmp/fullboard-relationship-writes
//   (cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply \
//     fullboard-platform-local --local --persist-to /tmp/fullboard-relationship-writes --config wrangler.toml)
//   node crates/fullboard/migration/fixtures/database-relationship-writes-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-relationship-writes/v3
//
// The proof creates its project, user, database, collections and records through HTTP.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-relationship-writes-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-relationship-writes";
const key = "standard_synthetic_parity_relationship_writes";
const email = "writes-proof@example.test";
const password = "writes-proof-password";
const database = "writes-db";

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
    queueProducers: { EVENTS: "relationship-writes-events" },
    queueConsumers: { "relationship-writes-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-relationship-writes-key" },
  }),
);

const scenarios = [];
function check(name, body) {
  body();
  scenarios.push(name);
}

async function request(method, path, { json, cookie, status = 200, guest = false } = {}) {
  const headers = { "x-appwrite-project": project };
  if (cookie) {
    headers.cookie = cookie;
  } else if (!guest) {
    headers["x-appwrite-key"] = key;
  }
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
  return text ? JSON.parse(text) : null;
}

const documents = (collection) => `/databases/${database}/collections/${collection}/documents`;
const document = (collection, id) => `${documents(collection)}/${id}`;
const select = (...values) => "?" + new URLSearchParams({ "queries[]": JSON.stringify({ method: "select", values }) });
const pause = () => new Promise((resolve) => setTimeout(resolve, 20));

async function available(collection, attribute) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const state = await request("GET", `/databases/${database}/collections/${collection}/attributes/${attribute}`);
    if (state.status === "available") return state;
    if (state.status === "failed") throw new Error(`attribute ${attribute} failed: ${state.error}`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`attribute ${attribute} did not become available`);
}

async function relationship(collection, definition) {
  const created = await request("POST", `/databases/${database}/collections/${collection}/attributes/relationship`, {
    status: 202,
    json: definition,
  });
  const read = await available(collection, definition.key);
  return { created, read };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(
        project,
        digest,
        JSON.stringify([
          "databases.read",
          "databases.write",
          "collections.read",
          "collections.write",
          "documents.read",
          "documents.write",
          "users.read",
          "users.write",
        ]),
      ),
  ]);

  await request("POST", "/users", {
    status: 201,
    json: { userId: "writes-client", email, password, name: "Writes client" },
  });
  const session = await runtime.dispatchFetch("http://127.0.0.1/v1/account/sessions/email", {
    method: "POST",
    headers: { "x-appwrite-project": project, "content-type": "application/json" },
    body: JSON.stringify({ email, password }),
  });
  assert.equal(session.status, 201);
  const cookie = session.headers.get("set-cookie")?.split(";")[0];
  assert.ok(cookie, "a session cookie is required for the client half");

  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  for (const collection of ["parents", "children", "tags"]) {
    await request("POST", `/databases/${database}/collections`, {
      status: 201,
      json: { collectionId: collection, name: collection, documentSecurity: true, permissions: [] },
    });
    await request("POST", `/databases/${database}/collections/${collection}/attributes/string`, {
      status: 202,
      json: { key: "note", size: 16, required: false },
    });
    await available(collection, "note");
  }

  const children = await relationship("parents", {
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
  await relationship("children", {
    relatedCollectionId: "tags",
    type: "manyToOne",
    twoWay: false,
    key: "favorite",
    twoWayKey: "favoriteOf",
    onDelete: "setNull",
  });
  await relationship("children", {
    relatedCollectionId: "tags",
    type: "oneToOne",
    twoWay: false,
    key: "badge",
    twoWayKey: "badgeOf",
    onDelete: "setNull",
  });
  check("a relationship create answers processing and reads available", () => {
    assert.equal(children.created.status, "processing");
    assert.equal(children.read.status, "available");
  });

  const open = ['read("any")', 'update("any")'];
  await request("POST", documents("parents"), { status: 201, json: { documentId: "p1", data: { note: "p1" }, permissions: open } });
  for (const id of ["c1", "c2"]) {
    await request("POST", documents("children"), { status: 201, json: { documentId: id, data: { note: id }, permissions: open } });
  }
  for (const id of ["t1", "t2"]) {
    await request("POST", documents("tags"), { status: 201, json: { documentId: id, data: { note: id }, permissions: open } });
  }
  await request("POST", documents("tags"), { status: 201, json: { documentId: "hidden", data: { note: "hidden" }, permissions: [] } });

  const stamp = async (collection, id) => (await request("GET", document(collection, id))).$updatedAt;

  // ------------------------------------------------------------ $updatedAt on virtual relationships
  const p1Before = await stamp("parents", "p1");
  const c1Before = await stamp("children", "c1");
  const t1Before = await stamp("tags", "t1");
  await pause();
  const linked = await request("PATCH", document("parents", "p1"), { json: { data: { children: ["c1"], tags: ["t1"] } } });
  const p1Linked = await stamp("parents", "p1");
  const c1Linked = await stamp("children", "c1");
  const t1Linked = await stamp("tags", "t1");
  await pause();
  await request("PATCH", document("parents", "p1"), { json: { data: { children: ["c1"], tags: ["t1"] } } });
  const p1Same = await stamp("parents", "p1");
  await pause();
  await request("PATCH", document("parents", "p1"), { json: { data: { children: ["c2"] } } });
  const c1Detached = await request("GET", document("children", "c1"));
  const c2Linked = await request("GET", document("children", "c2"));
  check("a changed virtual relationship refreshes the parent, the same ids do not", () => {
    assert.notEqual(p1Linked, p1Before);
    assert.equal(linked.$updatedAt, p1Linked);
    assert.equal(p1Same, p1Linked);
  });
  check("a related row whose inverse key changes is refreshed, a manyToMany link is not", () => {
    assert.notEqual(c1Linked, c1Before);
    assert.equal(t1Linked, t1Before);
    assert.equal(c1Detached.parent, null);
    assert.notEqual(c1Detached.$updatedAt, c1Linked);
    assert.equal(c2Linked.parent, "p1");
  });

  // ----------------------------------------------------------------- update response keys
  await request("PATCH", document("children", "c2"), { json: { data: { favorite: "t1" } } });
  const noteOnly = await request("PATCH", document("children", "c2"), { json: { data: { note: "renamed" } } });
  check("an update keeps a named manyToOne parent key and drops unchanged null and child keys", () => {
    assert.equal(noteOnly.favorite.$id, "t1");
    assert.equal(Object.hasOwn(noteOnly, "badge"), false, "a null oneToOne key is removed");
    assert.equal(Object.hasOwn(noteOnly, "parent"), false, "a oneToMany child key is removed");
  });
  const badge = await request("PATCH", document("children", "c2"), { json: { data: { badge: "t2" } } });
  check("an update populates the stored key it was given", () => {
    assert.equal(badge.badge.$id, "t2");
    assert.equal(badge.favorite.$id, "t1");
  });

  // ----------------------------------------------------------------- unreadable related row
  await request("PATCH", document("children", "c1"), { json: { data: { favorite: "hidden" } } });
  const hidden = await request("GET", `${document("children", "c1")}${select("note", "favorite.*")}`, { cookie });
  check("an unreadable related row is the response model's empty document", () => {
    assert.deepEqual(hidden.favorite, {
      $databaseId: database,
      $collectionId: "children",
      $sequence: "",
      $createdAt: "",
      $updatedAt: "",
    });
  });

  // ----------------------------------------------------------------- refusal messages
  const scalar = await request("PATCH", document("parents", "p1"), { status: 400, json: { data: { tags: "t1" } } });
  const list = await request("PATCH", document("children", "c1"), { status: 400, json: { data: { favorite: ["t1"] } } });
  const invalid = await request("PATCH", document("children", "c1"), { status: 400, json: { data: { favorite: "bad id!" } } });
  const structure = await request("POST", documents("parents"), {
    status: 400,
    json: { documentId: "p-bad", data: { note: "p", children: [{ $id: "c-bad", note: 123 }] } },
  });
  check("relationship values are refused with the reference messages", () => {
    assert.equal(scalar.type, "relationship_value_invalid");
    assert.equal(
      scalar.message,
      "Invalid relationship value. Must be either an array of documents or document IDs, string given.",
    );
    assert.equal(list.type, "relationship_value_invalid");
    assert.equal(list.message, "Invalid relationship value. Must be either a document ID or a document, array given.");
    assert.equal(invalid.type, "relationship_value_invalid");
    assert.equal(
      invalid.message,
      "Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char",
    );
    assert.equal(
      structure.message,
      'Invalid document structure: Attribute "note" has invalid type. Value must be a valid string and no longer than 16 chars',
    );
  });

  // ----------------------------------------------------------------- transactions
  const tx = await request("POST", "/databases/transactions", { status: 201, json: { ttl: 120 } });
  const staged = await request("POST", documents("parents"), {
    status: 201,
    json: {
      documentId: "p2",
      data: { note: "p2", children: [{ $id: "c-nested", note: "nested" }] },
      permissions: open,
      transactionId: tx.$id,
    },
  });
  check("a nested document of a staged write has empty model fields", () => {
    assert.equal(staged.children[0].$id, "c-nested");
    assert.equal(staged.children[0].$sequence, "");
    assert.equal(staged.children[0].$createdAt, "");
    assert.equal(staged.children[0].$updatedAt, "");
  });
  await request("PATCH", `/databases/transactions/${tx.$id}`, { json: { commit: true } });

  const p1Committed = await stamp("parents", "p1");
  const c2Committed = await stamp("children", "c2");
  await pause();
  const relink = await request("POST", "/databases/transactions", { status: 201, json: { ttl: 120 } });
  await request("PATCH", document("parents", "p1"), {
    json: { data: { children: ["c1"], tags: ["t1", "t2"] }, transactionId: relink.$id },
  });
  await request("PATCH", `/databases/transactions/${relink.$id}`, { json: { commit: true } });
  const p1Relinked = await request("GET", `${document("parents", "p1")}${select("*", "children.*", "tags.*")}`);
  const c2Relinked = await request("GET", document("children", "c2"));
  check("a committed transaction refreshes the parent and the detached child", () => {
    assert.notEqual(p1Relinked.$updatedAt, p1Committed);
    assert.deepEqual(
      p1Relinked.children.map((child) => child.$id),
      ["c1"],
    );
    assert.deepEqual(p1Relinked.tags.map((tag) => tag.$id).sort(), ["t1", "t2"]);
    assert.equal(c2Relinked.parent, null);
    assert.notEqual(c2Relinked.$updatedAt, c2Committed);
  });

  // ----------------------------------------------------------------- upserts and transaction reads
  await request("POST", documents("children"), { status: 201, json: { documentId: "c3", data: { note: "c3" }, permissions: open } });
  const upserted = await request("PUT", document("parents", "p3"), {
    json: { data: { note: "p3", children: ["c3"] }, permissions: open },
  });
  check("an upsert answers with its relationships populated", () => {
    assert.deepEqual(
      upserted.children.map((child) => child.$id),
      ["c3"],
    );
    assert.equal(Object.hasOwn(upserted.children[0], "parent"), false, "the inverse key is removed");
  });

  const reading = await request("POST", "/databases/transactions", { status: 201, json: { ttl: 120 } });
  const pendingChild = await request("GET", `${document("children", "c1")}?transactionId=${reading.$id}`);
  check("a read inside a transaction populates the committed row and keeps unset stored keys", () => {
    assert.equal(pendingChild.parent.$id, "p1");
    assert.equal(Object.hasOwn(pendingChild, "badge"), true);
    assert.equal(pendingChild.badge, null);
  });
  await request("DELETE", document("children", "c3"), { status: 204, json: { transactionId: reading.$id } });
  await request("DELETE", document("children", "c3"), { status: 204 });
  const gone = await request("PATCH", `/databases/transactions/${reading.$id}`, { status: 404, json: { commit: true } });
  check("a staged delete of a row deleted meanwhile fails the commit as not found", () => {
    assert.equal(gone.type, "document_not_found");
    assert.equal(gone.message, "Document with the requested ID 'c3' could not be found.");
  });

  for (const name of scenarios) console.log(`ok - ${name}`);
  console.log(`database-relationship-writes-proof: ${scenarios.length} checks passed`);
} finally {
  await runtime.dispose();
}
