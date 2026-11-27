// Relationship shape proof: the record and attribute bodies a relationship
// produces, as the frozen reference returns them.
//
// What it proves, each against the reference source:
//   * A relationship attribute has no `default` key, on its create response, its
//     read, the attribute list and the collection body
//     (`Response/Model/AttributeRelationship.php` declares no `default` rule and
//     `Response::output()` emits only declared rules).
//   * A read without `select` does not populate relationships
//     (`Documents/Get.php` and `XList.php` read through `skipRelationships()`): a
//     key the row stores is its related id or `null`, and a key it does not store
//     (`oneToMany` parent, `manyToMany`) is absent, because utopia-php/database
//     10.1.4 `SQL::createRelationship()` adds no column for it and `decode()` only
//     copies keys the row has. The child side of a one-way `oneToMany` is a column
//     of the child table, so a plain child read returns it.
//   * A create or update returns its relationships populated
//     (`Trait/Documents.php` `createDocuments()`/`updateDocument()` call
//     `Relationships::populateDocuments()`): a stored key becomes the related
//     document, a virtual key the list of related documents (`[]` when there is
//     none), related documents lose the inverse key, the second level loses every
//     relationship key (`RELATION_MAX_DEPTH = 3`), and a create keeps only the
//     stored keys it was given.
//   * `select("root.*")` expands the related row whole: its stored keys stay ids,
//     its virtual keys and the inverse key are absent, and a related row the caller
//     cannot read is an empty `Document`: the response model writes the route's
//     database and collection and empty `$sequence`, `$createdAt` and `$updatedAt`
//     (the body the reference returned for `relationship_select_anonymous_scalar_null`
//     in the A/B campaign).
//   * A one-way relationship's `onDelete` can be changed (10.1.4
//     `updateRelationship()` has no one-way refusal).
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-relationship-shape-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>
//
// Apply the bundle's migrations to the persistence directory first. The proof
// creates its project, user, database, collections and records through HTTP.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-relationship-shape-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-relationship-shape";
const key = "standard_synthetic_parity_relationship_shape";
const email = "shape-proof@example.test";
const password = "shape-proof-password";
const database = "shape-db";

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
    queueProducers: { EVENTS: "relationship-shape-events" },
    queueConsumers: { "relationship-shape-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-relationship-shape-key" },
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
  return { body: text ? JSON.parse(text) : null, headers: response.headers };
}

const documents = (collection) => `/databases/${database}/collections/${collection}/documents`;
const select = (...values) => "?" + new URLSearchParams({ "queries[]": JSON.stringify({ method: "select", values }) });

async function available(collection, attribute) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const state = await request("GET", `/databases/${database}/collections/${collection}/attributes/${attribute}`);
    if (state.body.status === "available") return state.body;
    if (state.body.status === "failed") throw new Error(`attribute ${attribute} failed: ${state.body.error}`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`attribute ${attribute} did not become available`);
}

async function relationship(collection, definition) {
  const created = await request("POST", `/databases/${database}/collections/${collection}/attributes/relationship`, {
    status: 202,
    json: definition,
  });
  await available(collection, definition.key);
  return created.body;
}

const relationshipKeys = ["children", "links", "offspring", "root", "middle", "parents", "shapeRoot"];
const keysOf = (document) => relationshipKeys.filter((name) => Object.hasOwn(document, name)).sort();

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
    json: { userId: "shape-client", email, password, name: "Shape client" },
  });
  const session = await request("POST", "/account/sessions/email", {
    json: { email, password },
    guest: true,
    status: 201,
  });
  const cookie = session.headers.get("set-cookie")?.split(";")[0];
  assert.ok(cookie, "a session cookie is required for the client half");

  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  for (const collection of ["roots", "middles", "leaves"]) {
    await request("POST", `/databases/${database}/collections`, {
      status: 201,
      json: {
        collectionId: collection,
        name: collection,
        documentSecurity: true,
        permissions: collection === "roots" ? [] : ['read("any")'],
      },
    });
    await request("POST", `/databases/${database}/collections/${collection}/attributes/string`, {
      status: 202,
      json: { key: "note", size: 64, required: false },
    });
    await available(collection, "note");
  }

  const childrenAttribute = await relationship("roots", {
    relatedCollectionId: "middles",
    type: "oneToMany",
    twoWay: true,
    key: "children",
    twoWayKey: "root",
    onDelete: "cascade",
  });
  await relationship("roots", {
    relatedCollectionId: "leaves",
    type: "manyToMany",
    twoWay: true,
    key: "links",
    twoWayKey: "parents",
    onDelete: "setNull",
  });
  await relationship("middles", {
    relatedCollectionId: "leaves",
    type: "oneToMany",
    twoWay: true,
    key: "children",
    twoWayKey: "middle",
    onDelete: "cascade",
  });
  // One-way: no attribute on `leaves`, but the reference's child column exists there.
  await relationship("roots", {
    relatedCollectionId: "leaves",
    type: "oneToMany",
    twoWay: false,
    key: "offspring",
    twoWayKey: "shapeRoot",
    onDelete: "restrict",
  });

  const attributeRead = await request("GET", `/databases/${database}/collections/roots/attributes/children`);
  const attributeList = await request("GET", `/databases/${database}/collections/roots/attributes`);
  const collectionRead = await request("GET", `/databases/${database}/collections/roots`);
  check("relationship attribute has no default", () => {
    assert.equal(Object.hasOwn(childrenAttribute, "default"), false);
    assert.equal(childrenAttribute.relationType, "oneToMany");
    assert.equal(Object.hasOwn(attributeRead.body, "default"), false);
    for (const entry of attributeList.body.attributes) {
      if (entry.type === "relationship") assert.equal(Object.hasOwn(entry, "default"), false, entry.key);
    }
    for (const entry of collectionRead.body.attributes) {
      if (entry.type === "relationship") assert.equal(Object.hasOwn(entry, "default"), false, entry.key);
    }
  });

  const r1 = await request("POST", documents("roots"), {
    status: 201,
    json: { documentId: "r1", data: { note: "r1" }, permissions: ['read("any")'] },
  });
  check("create populates virtual keys as empty lists", () => {
    assert.deepEqual(keysOf(r1.body), ["children", "links", "offspring"]);
    assert.deepEqual(r1.body.children, []);
    assert.deepEqual(r1.body.links, []);
    assert.deepEqual(r1.body.offspring, []);
  });

  const m1 = await request("POST", documents("middles"), {
    status: 201,
    json: { documentId: "m1", data: { root: "r1" }, permissions: ['read("any")'] },
  });
  check("create populates a stored key with the related document", () => {
    assert.deepEqual(keysOf(m1.body), ["children", "root"]);
    assert.deepEqual(m1.body.children, []);
    assert.equal(m1.body.root.$id, "r1");
    assert.equal(m1.body.root.note, "r1");
    // The related document drops its inverse key and populates the rest.
    assert.deepEqual(keysOf(m1.body.root), ["links", "offspring"]);
    assert.deepEqual(m1.body.root.links, []);
  });

  const l1 = await request("POST", documents("leaves"), {
    status: 201,
    json: { documentId: "l1", data: { note: "l1", middle: "m1" }, permissions: ['read("any")'] },
  });
  const l2 = await request("POST", documents("leaves"), {
    status: 201,
    json: { documentId: "l2", data: { note: "l2" }, permissions: ['read("any")'] },
  });
  check("create keeps only the stored keys it was given and stops at the second level", () => {
    assert.deepEqual(keysOf(l1.body), ["middle", "parents"]);
    assert.deepEqual(l1.body.parents, []);
    assert.equal(l1.body.middle.$id, "m1");
    assert.deepEqual(keysOf(l1.body.middle), ["root"]);
    assert.equal(l1.body.middle.root.$id, "r1");
    assert.deepEqual(keysOf(l1.body.middle.root), []);
    // An unset stored key the create did not name is not part of the response.
    assert.deepEqual(keysOf(l2.body), ["parents"]);
  });

  const leafRead = await request("GET", `${documents("leaves")}/l1`);
  const rootRead = await request("GET", `${documents("roots")}/r1`);
  const middleList = await request("GET", documents("middles"));
  check("a read without select returns stored keys and omits virtual keys", () => {
    assert.equal(leafRead.body.middle, "m1");
    assert.equal(leafRead.body.shapeRoot, null);
    assert.deepEqual(keysOf(leafRead.body), ["middle", "shapeRoot"]);
    assert.deepEqual(keysOf(rootRead.body), []);
    assert.equal(middleList.body.documents.length, 1);
    assert.equal(middleList.body.documents[0].root, "r1");
    assert.deepEqual(keysOf(middleList.body.documents[0]), ["root"]);
  });

  const linked = await request("PATCH", `${documents("roots")}/r1`, { json: { data: { links: ["l1", "l2"] } } });
  check("update populates every relationship two levels deep", () => {
    assert.deepEqual(keysOf(linked.body), ["children", "links", "offspring"]);
    assert.deepEqual(
      linked.body.links.map((leaf) => leaf.$id),
      ["l1", "l2"],
    );
    assert.deepEqual(keysOf(linked.body.links[0]), ["middle"]);
    assert.equal(linked.body.links[0].middle.$id, "m1");
    assert.deepEqual(keysOf(linked.body.links[0].middle), []);
    assert.deepEqual(
      linked.body.children.map((middle) => middle.$id),
      ["m1"],
    );
    assert.deepEqual(keysOf(linked.body.children[0]), ["children"]);
    assert.deepEqual(
      linked.body.children[0].children.map((leaf) => leaf.$id),
      ["l1"],
    );
    assert.deepEqual(keysOf(linked.body.children[0].children[0]), []);
  });

  const expanded = await request("GET", `${documents("middles")}/m1${select("note", "root.*")}`);
  check("select expands one level and keeps the related row's stored keys", () => {
    assert.equal(expanded.body.root.$id, "r1");
    assert.deepEqual(keysOf(expanded.body), ["root"]);
    assert.deepEqual(keysOf(expanded.body.root), []);
  });

  await request("POST", documents("roots"), {
    status: 201,
    json: { documentId: "r2", data: { note: "hidden" }, permissions: [] },
  });
  await request("POST", documents("middles"), {
    status: 201,
    json: { documentId: "m2", data: { root: "r2" }, permissions: ['read("any")'] },
  });
  const hidden = await request("GET", `${documents("middles")}/m2${select("*", "root.*")}`, { cookie });
  const plain = await request("GET", `${documents("middles")}/m2`, { cookie });
  check("an unreadable related document is an empty document", () => {
    assert.deepEqual(hidden.body.root, {
      $databaseId: database,
      $collectionId: "middles",
      $sequence: "",
      $createdAt: "",
      $updatedAt: "",
    });
    assert.equal(plain.body.root, "r2");
  });

  const oneWay = await request("PATCH", `/databases/${database}/collections/roots/attributes/offspring/relationship`, {
    json: { onDelete: "cascade" },
  });
  const oneWayRead = await request("GET", `/databases/${database}/collections/roots/attributes/offspring`);
  check("a one-way relationship's onDelete can be changed", () => {
    assert.equal(oneWay.body.onDelete, "cascade");
    assert.equal(oneWay.body.twoWay, false);
    assert.equal(Object.hasOwn(oneWay.body, "default"), false);
    assert.equal(oneWayRead.body.onDelete, "cascade");
  });

  for (const name of scenarios) console.log(`ok - ${name}`);
  console.log(`database-relationship-shape-proof: ${scenarios.length} checks passed`);
} finally {
  await runtime.dispose();
}
