// Relation integrity proof: a many-to-many value must name an existing record
// of the related collection in the same project and database. A missing or
// foreign-project id answers 400 relationship_value_invalid and writes no
// junction row.
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-relation-integrity-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-relation-integrity-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-relation-integrity";
const other = "parity-relation-integrity-other";
const key = "standard_synthetic_parity_relation_integrity";
const digest = createHash("sha256").update(key).digest("hex");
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
    queueProducers: { EVENTS: "relation-integrity-events" },
    queueConsumers: { "relation-integrity-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-relation-integrity-key" },
  }),
);

async function request(tenant, method, path, { json, status = 200 } = {}) {
  const headers = { "x-appwrite-project": tenant, "x-appwrite-key": key };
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

async function available(tenant, path) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const model = await request(tenant, "GET", path);
    if (model.status === "available") return;
    if (model.status === "failed") throw new Error(`${path}: ${model.error}`);
    await wait(100);
  }
  throw new Error(`${path} did not become available`);
}

async function seed(tenant, database, childId) {
  await request(tenant, "POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  for (const collectionId of ["parents", "children"]) {
    await request(tenant, "POST", `/databases/${database}/collections`, {
      status: 201,
      json: { collectionId, name: collectionId, documentSecurity: true, permissions: [] },
    });
    await request(tenant, "POST", `/databases/${database}/collections/${collectionId}/attributes/string`, {
      status: 202,
      json: { key: "name", size: 64, required: false },
    });
    await available(tenant, `/databases/${database}/collections/${collectionId}/attributes/name`);
  }
  await request(tenant, "POST", `/databases/${database}/collections/parents/attributes/relationship`, {
    status: 202,
    json: {
      key: "links",
      type: "relationship",
      relatedCollectionId: "children",
      relationType: "manyToMany",
      twoWay: true,
      twoWayKey: "parents",
    },
  });
  await available(tenant, `/databases/${database}/collections/parents/attributes/links`);
  await available(tenant, `/databases/${database}/collections/children/attributes/parents`);
  await request(tenant, "POST", `/databases/${database}/collections/children/documents`, {
    status: 201,
    json: { documentId: childId, data: { name: childId } },
  });
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?), (?)").bind(project, other),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?), (?, ?, ?)")
      .bind(
        project,
        digest,
        JSON.stringify(["databases.read", "databases.write", "collections.read", "collections.write", "documents.read", "documents.write"]),
        other,
        digest,
        JSON.stringify(["databases.read", "databases.write", "collections.read", "collections.write", "documents.read", "documents.write"]),
      ),
  ]);

  await seed(project, "relation-db", "local-child");
  await seed(other, "relation-db", "foreign-child");

  await request(project, "POST", "/databases/relation-db/collections/parents/documents", {
    status: 201,
    json: { documentId: "valid", data: { name: "valid", links: ["local-child"] } },
  });
  const invalid = await request(project, "POST", "/databases/relation-db/collections/parents/documents", {
    status: 400,
    json: { documentId: "invalid", data: { name: "invalid", links: ["missing-child"] } },
  });
  assert.equal(invalid.type, "relationship_value_invalid");
  const foreign = await request(project, "POST", "/databases/relation-db/collections/parents/documents", {
    status: 400,
    json: { documentId: "foreign", data: { name: "foreign", links: ["foreign-child"] } },
  });
  assert.equal(foreign.type, "relationship_value_invalid");

  const rows = await db
    .prepare(
      `SELECT parent_id, child_id FROM platform_record_relations
       WHERE project_id=?1 AND database_id='relation-db' AND parent_collection_id='parents' AND parent_key='links'
       ORDER BY parent_id`,
    )
    .bind(project)
    .all();
  assert.deepEqual(rows.results, [{ parent_id: "valid", child_id: "local-child" }], "only the valid edge exists");

  const invalidRows = await db
    .prepare("SELECT count(*) AS n FROM platform_record_relations WHERE project_id=?1 AND parent_id IN ('invalid','foreign')")
    .bind(project)
    .first();
  assert.equal(invalidRows.n, 0, "rejected relations leave no junction rows");

  console.log("database-relation-integrity-proof: all checks passed");
} finally {
  await runtime.dispose();
}