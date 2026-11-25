// Aggregate, distinct and VectorsDB similarity proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-aggregate-vector-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-aggregate-vector-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-aggregate-vector";
const key = "standard_synthetic_parity_aggregate_vector";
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
    queueProducers: { EVENTS: "aggregate-events" },
    queueConsumers: { "aggregate-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-aggregate-key" },
  }),
);

async function request(method, path, { json, query, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  let url = "http://127.0.0.1/v1" + path;
  if (query?.length) {
    const params = new URLSearchParams();
    for (const entry of query) {
      params.append("queries[]", JSON.stringify(entry));
    }
    url += "?" + params.toString();
  }
  const response = await runtime.dispatchFetch(url, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

const q = (method, attribute = "", values = [], alias = "") =>
  ({ method, ...(attribute ? { attribute } : {}), ...(alias ? { alias } : {}), values });

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest, JSON.stringify(["databases.read", "databases.write", "collections.read", "collections.write", "documents.read", "documents.write", "vectorsdb.write", "vectorsdb.read", "vectorsdb.collections.read", "vectorsdb.collections.write", "vectorsdb.documents.read", "vectorsdb.documents.write"])),
  ]);

  const database = "aggregate-db";
  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: { collectionId: "movies", name: "movies", documentSecurity: true, permissions: ["read(\"any\")"] },
  });
  await request("POST", `/databases/${database}/collections/movies/attributes/string`, {
    status: 202,
    json: { key: "title", size: 128, required: false },
  });
  await request("POST", `/databases/${database}/collections/movies/attributes/integer`, {
    status: 202,
    json: { key: "releaseYear", required: false },
  });
  for (const key of ["title", "releaseYear"]) {
    for (let attempt = 0; attempt < 120; attempt += 1) {
      const attribute = await request("GET", `/databases/${database}/collections/movies/attributes/${key}`);
      if (attribute.status === "available") break;
      if (attribute.status === "failed") throw new Error(`${key}: ${attribute.error}`);
      await wait(100);
    }
  }
  for (const [documentId, title, releaseYear] of [
    ["m1", "Captain America", 1944],
    ["m2", "Spider-Man", 2017],
    ["m3", "Spider-Man", 2019],
    ["m4", "Captain Marvel", 2019],
  ]) {
    await request("POST", `/databases/${database}/collections/movies/documents`, {
      status: 201,
      json: { documentId, data: { title, releaseYear } },
    });
  }

  let result = await request("GET", `/databases/${database}/collections/movies/documents`, {
    query: [q("count", "*", [], "total")],
  });
  assert.equal(result.documents.length, 1);
  assert.equal(result.documents[0].total, 4, "count(*)");

  result = await request("GET", `/databases/${database}/collections/movies/documents`, {
    query: [q("sum", "releaseYear", [], "years"), q("avg", "releaseYear", [], "average"), q("min", "releaseYear", [], "first"), q("max", "releaseYear", [], "last")],
  });
  assert.equal(result.documents[0].years, 1944 + 2017 + 2019 + 2019);
  assert.equal(result.documents[0].average, (1944 + 2017 + 2019 + 2019) / 4);
  assert.equal(result.documents[0].first, 1944);
  assert.equal(result.documents[0].last, 2019);

  result = await request("GET", `/databases/${database}/collections/movies/documents`, {
    query: [q("count", "*", [], "total"), q("groupBy", "", ["title"]), q("having", "", [q("greaterThanEqual", "total", [2])])],
  });
  assert.deepEqual(result.documents, [{ title: "Spider-Man", total: 2 }]);

  result = await request("GET", `/databases/${database}/collections/movies/documents`, {
    query: [q("select", "", ["releaseYear"]), q("distinct")],
  });
  assert.deepEqual(result.documents.map((row) => row.releaseYear).sort(), [1944, 2017, 2019]);

  // VectorsDB: the collection's dimension creates the implicit embeddings
  // attribute; similarity queries order ascending by distance and expose
  // `$distance`.
  await request("POST", "/vectorsdb", { status: 201, json: { databaseId: "vector-db", name: "vectors" } });
  await request("POST", "/vectorsdb/vector-db/collections", {
    status: 201,
    json: { collectionId: "docs", name: "docs", documentSecurity: true, dimension: 3, permissions: ["read(\"any\")"] },
  });
  for (const [documentId, vector] of [
    ["v1", [1, 0, 0]],
    ["v2", [0, 1, 0]],
    ["v3", [0.5, 0.5, 0]],
  ]) {
    await request("POST", "/vectorsdb/vector-db/collections/docs/documents", {
      status: 201,
      json: { documentId, data: { embeddings: vector } },
    });
  }
  result = await request("GET", "/vectorsdb/vector-db/collections/docs/documents", {
    query: [q("vectorCosine", "embeddings", [[1, 0, 0]])],
  });
  assert.equal(result.documents[0].$id, "v1", "cosine ordering puts the identical vector first");
  assert.equal(result.documents[0].$distance, 0);
  assert.ok(result.documents.every((row) => typeof row.$distance === "number"));

  result = await request("GET", "/vectorsdb/vector-db/collections/docs/documents", {
    query: [q("vectorEuclidean", "embeddings", [[1, 0, 0]]), q("limit", "", [1])],
  });
  assert.equal(result.documents.length, 1);
  assert.equal(result.documents[0].$id, "v1");

  const bad = await request("GET", "/vectorsdb/vector-db/collections/docs/documents", {
    status: 400,
    query: [q("vectorCosine", "embeddings", [[1, 0]])],
  });
  assert.equal(bad.type, "general_query_invalid");

  console.log("database-aggregate-vector-proof: all checks passed");
} finally {
  await runtime.dispose();
}