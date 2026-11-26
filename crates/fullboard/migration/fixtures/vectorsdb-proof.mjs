// VectorsDB and embeddings proof.
//
// Covers the vector surface end to end against a built Worker bundle:
//
//   * database and collection create with the reference dimension range
//     (1..16000), the implicit `embeddings`/`metadata` attributes and the
//     `_key_metadata` object index;
//   * index lifecycle for every VectorsDB index type — `hnsw_cosine`,
//     `hnsw_dot`, `hnsw_euclidean` and `object` — from the 202 `processing`
//     answer through the queued schema job to `available`, then delete (204,
//     404 after the job settles);
//   * duplicate (`409 index_already_exists`), unknown type (`flat` is not in
//     the reference whitelist; the exact-scan fallback is a query with no
//     index), wrong attribute, multi-attribute, orders/lengths, key and scope
//     errors;
//   * document create, patch, upsert (200, as the reference action answers),
//     bulk upsert, delete and bulk delete, required and dimension/type
//     validation on every write;
//   * `vectorCosine`, `vectorDot` and `vectorEuclidean` ordering, exact
//     `$distance` values (cosine distance, negative inner product and
//     Euclidean distance), ascending order with explicit order tie-breaking,
//     `limit`/`offset`, `total`, filters combined with a vector query, and the
//     absence of `$distance` outside a vector query;
//   * query validation: wrong dimension, non-vector attribute, malformed
//     values, two vector queries, aggregate/distinct/groupBy combinations,
//     cursor (501), `orderVectorDistance` (501) and vector on a single record;
//   * isolation across collections, databases and projects on identical IDs;
//   * embeddings through the deterministic local provider, the end-to-end
//     embeddings-to-vector-search flow, an unsupported provider name
//     (explicit `501 general_service_unsupported`), and a configured provider
//     that is unreachable, returns a mismatched vector count or errors (503,
//     never fabricated vectors).
//
// The proof applies the Worker migrations itself, seeds two isolated projects
// and drives the REST routes. It has no queue consumer: each 202 is settled
// deterministically, exactly as a successful `schema_writes::apply` would.
//
// Usage:
//   node crates/fullboard/migration/fixtures/vectorsdb-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory> [migrations directory]

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory, migrationsArgument] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node vectorsdb-proof.mjs <worker bundle directory> <local D1 persistence directory> [migrations directory]",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "parity-vectorsdb";
const otherProject = "parity-vectorsdb-b";
const key = "standard_synthetic_vectorsdb";
const readKey = "standard_synthetic_vectorsdb_read";
const noIndexKey = "standard_synthetic_vectorsdb_noindex";
const otherKey = "standard_synthetic_vectorsdb_b";
const digest = (value) => createHash("sha256").update(value).digest("hex");

const vectorScopes = [
  "vectorsdb.read",
  "vectorsdb.write",
  "vectorsdb.collections.read",
  "vectorsdb.collections.write",
  "vectorsdb.documents.read",
  "vectorsdb.documents.write",
  "vectorsdb.indexes.read",
  "vectorsdb.indexes.write",
  "embeddings.write",
];
const readScopes = [
  "vectorsdb.read",
  "vectorsdb.collections.read",
  "vectorsdb.documents.read",
  "vectorsdb.indexes.read",
];
const noIndexScopes = vectorScopes.filter((scope) => scope !== "vectorsdb.indexes.write");

const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "vectorsdb-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};
const fail = (scenario) => {
  scenarios.push({ id: "vectorsdb-proof:" + scenario, status: "failed" });
  console.error("failed", scenario);
};

rmSync(dataDirectory, { recursive: true, force: true });
mkdirSync(dataDirectory, { recursive: true });

/** Migrations contain triggers whose body carries semicolons. */
function splitStatements(sql) {
  const statements = [];
  let lines = [];
  let trigger = false;
  const flush = () => {
    const hasSql = lines.some((candidate) => {
      const value = candidate.trim();
      return value !== "" && !value.startsWith("--");
    });
    const statement = lines.join("\n").trim();
    if (hasSql && statement !== "") {
      statements.push(statement);
    }
    lines = [];
    trigger = false;
  };
  for (const line of sql.split(/\r?\n/)) {
    const trimmed = line.trim();
    lines.push(line);
    if (trimmed === "" || trimmed.startsWith("--")) {
      continue;
    }
    if (!trigger) {
      const firstLine = lines.find((candidate) => {
        const value = candidate.trim();
        return value !== "" && !value.startsWith("--");
      });
      trigger = /^CREATE\s+(?:TEMP\s+|TEMPORARY\s+)?TRIGGER\b/i.test(firstLine ?? "");
    }
    if (trigger) {
      if (/^END;\s*$/i.test(line)) {
        flush();
      }
      continue;
    }
    if (trimmed.endsWith(";")) {
      flush();
    }
  }
  flush();
  return statements;
}

function options(bindings = {}, outboundService) {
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
    // No consumer: the proof settles every schema job itself.
    queueProducers: { EVENTS: "vectors-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      // The reference keeps VectorsDB and embeddings behind their deployment
      // switches; an installation that provisions the engine enables them.
      _APP_VECTORSDB: "enabled",
      _APP_EMBEDDING: "enabled",
      _APP_EMBEDDING_PROVIDER: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-vectorsdb-key",
      ...bindings,
    },
    ...(outboundService ? { outboundService } : {}),
  });
}

async function boot(bindings, outboundService) {
  const runtime = new Miniflare(options(bindings, outboundService));
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

async function migrate(db, migrationsDirectory) {
  for (const file of readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort()) {
    for (const [index, sql] of splitStatements(readFileSync(resolve(migrationsDirectory, file), "utf8")).entries()) {
      try {
        await db.prepare(sql).run();
      } catch (error) {
        throw new Error(`migration ${file} statement ${index + 1} failed: ${error}\n${sql.slice(0, 400)}`);
      }
    }
  }
}

async function seed(db) {
  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?), (?)", project, otherProject),
    statement(
      `INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES
         (?,?,?),(?,?,?),(?,?,?),(?,?,?)`,
      project,
      digest(key),
      JSON.stringify(vectorScopes),
      project,
      digest(readKey),
      JSON.stringify(readScopes),
      project,
      digest(noIndexKey),
      JSON.stringify(noIndexScopes),
      otherProject,
      digest(otherKey),
      JSON.stringify(vectorScopes),
    ),
  ]);
}

/** `Query.*` wire shape: `{"method", "attribute", "values"}`. */
const q = (method, attribute = "", values = []) => ({
  method,
  ...(attribute ? { attribute } : {}),
  values,
});

const migrationsDirectory = resolve(
  migrationsArgument ?? new URL("../../worker/migrations", import.meta.url).pathname,
);

let runtime;
let database;
try {
  const main = await boot();
  runtime = main.runtime;
  database = main.db;
  await migrate(database, migrationsDirectory);
  await seed(database);

  const statement = (sql, ...values) => database.prepare(sql).bind(...values);

  async function request(method, path, body, requestOptions = {}) {
    const headers = {
      "x-appwrite-project": requestOptions.project ?? project,
      "x-appwrite-key": requestOptions.key ?? key,
    };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    let url = "http://127.0.0.1" + path;
    if (requestOptions.query?.length) {
      const params = new URLSearchParams();
      for (const entry of requestOptions.query) {
        params.append("queries[]", JSON.stringify(entry));
      }
      url += "?" + params.toString();
    }
    const response = await runtime.dispatchFetch(url, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null, text };
  }

  function expect(result, status, label) {
    assert.equal(result.status, status, `${label}: ${result.status} ${result.text}`);
    return result.body;
  }

  const byKey = (entries, keyName) => {
    const found = (entries ?? []).find((entry) => entry.key === keyName);
    assert.ok(found, `missing ${keyName} in ${JSON.stringify(entries)}`);
    return found;
  };

  async function settleAvailable(databaseId, collectionId, keyName) {
    await database.batch([
      statement(
        `UPDATE platform_collection_schema
           SET definition = json_set(definition, '$.status', 'available'),
               validation = CASE WHEN validation IS NOT NULL
                 THEN json_set(validation, '$.status', 'available') END
         WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key=?`,
        project,
        databaseId,
        collectionId,
        keyName,
      ),
      statement(
        "DELETE FROM platform_schema_jobs WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key=?",
        project,
        databaseId,
        collectionId,
        keyName,
      ),
    ]);
  }

  async function settleDeleted(databaseId, collectionId, keyName) {
    await database.batch([
      statement(
        "DELETE FROM platform_collection_schema WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key=?",
        project,
        databaseId,
        collectionId,
        keyName,
      ),
      statement(
        "DELETE FROM platform_schema_jobs WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key=?",
        project,
        databaseId,
        collectionId,
        keyName,
      ),
    ]);
  }

  const close = (actual, expected, label, epsilon = 1e-9) => {
    assert.ok(
      Math.abs(actual - expected) <= epsilon,
      `${label}: expected ${expected}, got ${actual}`,
    );
  };

  // -------------------------------------------------------------------
  // Database and collection lifecycle.
  // -------------------------------------------------------------------
  let created = expect(
    await request("POST", "/v1/vectorsdb", { databaseId: "vectors-shop", name: "Vector shop" }),
    201,
    "database create",
  );
  assert.equal(created.$id, "vectors-shop");
  assert.equal(created.type, "vectorsdb");
  assert.equal(created.status, "ready");
  assert.equal(created.enabled, true);
  passed("database_create");

  for (const dimension of [0, 16001, -1, 1.5, "3", null]) {
    const rejected = expect(
      await request("POST", "/v1/vectorsdb", { databaseId: "bad-vector-db", name: "Bad", dimension }),
      400,
      `dimension ${JSON.stringify(dimension)}`,
    );
    assert.equal(rejected.type, "general_argument_invalid", JSON.stringify(dimension));
  }
  const missingDimension = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", { collectionId: "no-dimension", name: "No dim" }),
    400,
    "missing dimension",
  );
  assert.equal(missingDimension.type, "general_argument_invalid");
  assert.equal(
    await statement("SELECT id FROM platform_database_catalog WHERE project_id=? AND id='bad-vector-db'", project).first(),
    null,
    "a rejected dimension leaves no database row",
  );
  passed("dimension_validation");

  created = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", {
      collectionId: "metrics",
      name: "Metric matrix",
      dimension: 3,
      permissions: ['read("any")'],
      documentSecurity: true,
    }),
    201,
    "collection create",
  );
  assert.equal(created.$id, "metrics");
  assert.equal(created.dimension, 3);
  assert.equal(created.databaseId, "vectors-shop");
  assert.equal(created.enabled, true);
  assert.equal(created.documentSecurity, true);
  assert.deepEqual(created.$permissions, ['read("any")']);
  // The reference create answers the metadata row it inserted before the
  // default attributes and index: they appear from the next read on.
  assert.deepEqual(created.attributes, []);
  assert.deepEqual(created.indexes, []);
  created = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics"),
    200,
    "collection get after create",
  );
  const attributes = Object.fromEntries(created.attributes.map((attribute) => [attribute.key, attribute]));
  assert.equal(attributes.embeddings.type, "vector");
  assert.equal(attributes.embeddings.size, 3);
  assert.equal(attributes.embeddings.required, true);
  assert.equal(attributes.embeddings.status, "available");
  assert.equal(attributes.metadata.type, "object");
  assert.equal(attributes.metadata.required, false);
  assert.deepEqual(attributes.metadata.default, {});
  assert.equal(created.indexes.length, 1);
  assert.equal(created.indexes[0].key, "_key_metadata");
  assert.equal(created.indexes[0].type, "object");
  assert.deepEqual(created.indexes[0].attributes, ["metadata"]);
  passed("collection_defaults");

  // A 1-dimension collection is the minimum the reference accepts.
  const minimal = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", {
      collectionId: "minimal",
      name: "Minimal",
      dimension: 1,
    }),
    201,
    "minimum dimension",
  );
  assert.equal(minimal.dimension, 1);
  const minimalRead = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/minimal"),
    200,
    "minimum dimension read",
  );
  assert.equal(minimalRead.attributes.find((attribute) => attribute.key === "embeddings").size, 1);
  passed("dimension_minimum");

  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", {
      collectionId: "other",
      name: "Other collection",
      dimension: 2,
    }),
    201,
    "second collection",
  );
  expect(
    await request("POST", "/v1/vectorsdb", { databaseId: "vectors-shop-b", name: "Second database" }),
    201,
    "second database",
  );
  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop-b/collections", {
      collectionId: "metrics",
      name: "Same identifiers",
      dimension: 3,
    }),
    201,
    "same collection identifiers in another database",
  );
  passed("collection_isolation_setup");

  // The displayed dimension can move without resizing the stored vector
  // attribute: writes keep validating against the attribute's `size`, as the
  // RFC records for the reference.
  let updated = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/minimal", { name: "Minimal", dimension: 5 }),
    200,
    "dimension update",
  );
  assert.equal(updated.dimension, 5);
  assert.equal(updated.attributes.find((attribute) => attribute.key === "embeddings").size, 1);
  const stillOne = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/minimal/documents", {
      documentId: "one",
      data: { embeddings: [1] },
    }),
    201,
    "write against the stored size after the dimension update",
  );
  assert.deepEqual(stillOne.embeddings, [1]);
  const nowFive = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/minimal/documents", {
      documentId: "five",
      data: { embeddings: [1, 2, 3, 4, 5] },
    }),
    400,
    "five components are still rejected",
  );
  assert.equal(nowFive.type, "document_invalid_structure");
  passed("dimension_update_keeps_attribute_size");

  // -------------------------------------------------------------------
  // Index lifecycle: three HNSW metrics and the object index.
  // -------------------------------------------------------------------
  const hnsw = [
    ["by_cosine", "hnsw_cosine"],
    ["by_dot", "hnsw_dot"],
    ["by_euclidean", "hnsw_euclidean"],
  ];
  for (const [indexKey, type] of hnsw) {
    const index = expect(
      await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes", {
        key: indexKey,
        type,
        attributes: ["embeddings"],
      }),
      202,
      `create ${type}`,
    );
    assert.equal(index.key, indexKey);
    assert.equal(index.type, type);
    assert.equal(index.status, "processing");
    assert.deepEqual(index.attributes, ["embeddings"]);
    assert.equal(index.description, "");
    const job = await statement(
      "SELECT action FROM platform_schema_jobs WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key=?",
      project,
      "vectors-shop",
      "metrics",
      indexKey,
    ).first();
    assert.deepEqual(job, { action: "create" }, `${type} queues a schema job`);
    await settleAvailable("vectors-shop", "metrics", indexKey);
    const settled = expect(
      await request("GET", `/v1/vectorsdb/vectors-shop/collections/metrics/indexes/${indexKey}`),
      200,
      `${type} available`,
    );
    assert.equal(settled.status, "available");
    assert.equal(settled.type, type);
  }
  passed("index_hnsw_lifecycle");

  const object = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes", {
      key: "by_metadata",
      type: "object",
      attributes: ["metadata"],
      description: "Object index over metadata",
    }),
    202,
    "object index create",
  );
  assert.equal(object.type, "object");
  assert.equal(object.description, "Object index over metadata");
  await settleAvailable("vectors-shop", "metrics", "by_metadata");
  const objectSettled = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_metadata"),
    200,
    "object index available",
  );
  assert.equal(objectSettled.status, "available");
  passed("index_object_lifecycle");

  let listed = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes"),
    200,
    "index list",
  );
  assert.equal(listed.total, 5);
  for (const [indexKey, type] of [...hnsw, ["by_metadata", "object"]]) {
    assert.equal(byKey(listed.indexes, indexKey).type, type);
  }
  passed("index_list");

  const duplicate = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes", {
      key: "by_cosine",
      type: "hnsw_cosine",
      attributes: ["embeddings"],
    }),
    409,
    "duplicate index key",
  );
  assert.equal(duplicate.type, "index_already_exists");
  passed("index_duplicate");

  const invalidType = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes", {
      key: "flat",
      type: "flat",
      attributes: ["embeddings"],
    }),
    400,
    "flat is not a reference index type",
  );
  assert.equal(invalidType.type, "general_argument_invalid");
  assert.equal(invalidType.message, "Invalid type for index 'flat': flat");

  const mismatched = [
    ["hnsw_on_object", { key: "bad_hnsw", type: "hnsw_cosine", attributes: ["metadata"] }, "index_invalid"],
    ["object_on_vector", { key: "bad_object", type: "object", attributes: ["embeddings"] }, "index_invalid"],
    ["hnsw_two_attributes", { key: "bad_two", type: "hnsw_cosine", attributes: ["embeddings", "metadata"] }, "index_invalid"],
    ["hnsw_orders", { key: "bad_orders", type: "hnsw_cosine", attributes: ["embeddings"], orders: ["ASC"] }, "index_invalid"],
    ["hnsw_lengths", { key: "bad_lengths", type: "hnsw_cosine", attributes: ["embeddings"], lengths: [3] }, "index_invalid"],
    ["object_orders", { key: "bad_obj_orders", type: "object", attributes: ["metadata"], orders: ["ASC"] }, "index_invalid"],
    ["key_on_object", { key: "bad_key", type: "key", attributes: ["metadata"] }, "index_invalid"],
    ["unique_on_vector", { key: "bad_unique", type: "unique", attributes: ["embeddings"] }, "index_invalid"],
    ["fulltext", { key: "bad_fulltext", type: "fulltext", attributes: ["embeddings"] }, "general_argument_invalid"],
    ["spatial", { key: "bad_spatial", type: "spatial", attributes: ["embeddings"] }, "general_argument_invalid"],
    ["no_attributes", { key: "bad_empty", type: "hnsw_cosine" }, "general_argument_invalid"],
    ["unknown_attribute", { key: "bad_unknown", type: "key", attributes: ["absent"] }, "attribute_unknown"],
    ["invalid_key", { key: "bad key", type: "hnsw_cosine", attributes: ["embeddings"] }, "general_argument_invalid"],
  ];
  for (const [label, body, type] of mismatched) {
    const rejected = expect(
      await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes", body),
      400,
      label,
    );
    assert.equal(rejected.type, type, `${label}: ${rejected.message}`);
  }
  passed("index_validation");

  // Scope and isolation on the index routes.
  const deniedRead = expect(
    await request(
      "POST",
      "/v1/vectorsdb/vectors-shop/collections/metrics/indexes",
      { key: "denied", type: "hnsw_cosine", attributes: ["embeddings"] },
      { key: readKey },
    ),
    401,
    "index create with the read key",
  );
  assert.equal(deniedRead.type, "general_unauthorized_scope");
  assert.match(deniedRead.message, /vectorsdb\.indexes\.write/);
  const deniedNoIndexScope = expect(
    await request(
      "POST",
      "/v1/vectorsdb/vectors-shop/collections/metrics/indexes",
      { key: "denied_two", type: "hnsw_cosine", attributes: ["embeddings"] },
      { key: noIndexKey },
    ),
    401,
    "index create without indexes.write",
  );
  assert.equal(deniedNoIndexScope.type, "general_unauthorized_scope");
  const crossCollection = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/other/indexes/by_cosine"),
    404,
    "index of another collection",
  );
  assert.equal(crossCollection.type, "index_not_found");
  const crossDatabase = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop-b/collections/metrics/indexes/by_cosine"),
    404,
    "index of another database",
  );
  assert.equal(crossDatabase.type, "index_not_found");
  const missingCollection = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/missing/indexes/by_cosine"),
    404,
    "index read on a missing collection",
  );
  assert.equal(missingCollection.type, "collection_not_found");
  const foreignProject = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_cosine", undefined, {
      project: otherProject,
      key: otherKey,
    }),
    404,
    "index read from another project",
  );
  assert.equal(foreignProject.type, "database_not_found");
  passed("index_isolation_and_scope");

  expect(
    await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_dot"),
    204,
    "index delete",
  );
  const deleting = await statement(
    "SELECT json_extract(definition,'$.status') AS status FROM platform_collection_schema WHERE project_id=? AND database_id=? AND collection_id=? AND kind='index' AND key='by_dot'",
    project,
    "vectors-shop",
    "metrics",
  ).first();
  assert.deepEqual(deleting, { status: "deleting" });
  await settleDeleted("vectors-shop", "metrics", "by_dot");
  const deleted = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_dot"),
    404,
    "deleted index read",
  );
  assert.equal(deleted.type, "index_not_found");
  const deletedTwice = expect(
    await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_dot"),
    404,
    "deleted index delete",
  );
  assert.equal(deletedTwice.type, "index_not_found");
  listed = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes"),
    200,
    "index list after delete",
  );
  assert.equal(listed.total, 4);
  passed("index_delete");

  // -------------------------------------------------------------------
  // Documents: create, validation, update, upsert, delete.
  // -------------------------------------------------------------------
  const documents = [
    ["v1", [1, 0, 0], { type: "a", rank: 1 }],
    ["v2", [0, 1, 0], { type: "b", rank: 2 }],
    ["v3", [0.5, 0.5, 0], { type: "a", rank: 3 }],
    ["v4", [2, 0, 0], { type: "c", rank: 4 }],
  ];
  for (const [documentId, embeddings, metadata] of documents) {
    const document = expect(
      await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", {
        documentId,
        data: { embeddings, metadata },
      }),
      201,
      `create ${documentId}`,
    );
    assert.equal(document.$id, documentId);
    assert.equal(document.$databaseId, "vectors-shop");
    assert.equal(document.$collectionId, "metrics");
    assert.deepEqual(document.embeddings, embeddings);
    assert.deepEqual(document.metadata, metadata);
    assert.equal(document.$distance, undefined, "a create carries no distance");
  }
  passed("document_create");

  const writeErrors = [
    ["missing_embeddings", { documentId: "no-vector", data: { metadata: {} } }, "document_invalid_structure"],
    ["short_vector", { documentId: "short", data: { embeddings: [1, 0] } }, "document_invalid_structure"],
    ["long_vector", { documentId: "long", data: { embeddings: [1, 0, 0, 0] } }, "document_invalid_structure"],
    ["string_components", { documentId: "strings", data: { embeddings: ["1", "0", "0"] } }, "document_invalid_structure"],
    ["metadata_array", { documentId: "meta", data: { embeddings: [1, 0, 0], metadata: [] } }, "document_invalid_structure"],
  ];
  for (const [label, body, type] of writeErrors) {
    const rejected = expect(
      await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", body),
      400,
      label,
    );
    assert.equal(rejected.type, type, `${label}: ${rejected.message}`);
  }
  const duplicateDocument = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", {
      documentId: "v1",
      data: { embeddings: [1, 0, 0] },
    }),
    409,
    "duplicate document",
  );
  assert.equal(duplicateDocument.type, "document_already_exists");
  passed("document_write_validation");

  let patched = expect(
    await request("PATCH", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v2", {
      data: { metadata: { type: "b", rank: 20 } },
    }),
    200,
    "patch metadata",
  );
  assert.deepEqual(patched.embeddings, [0, 1, 0], "a patch keeps the vector");
  assert.deepEqual(patched.metadata, { type: "b", rank: 20 });
  const patchedVector = expect(
    await request("PATCH", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v2", {
      data: { embeddings: [0, 0.5, 0.5] },
    }),
    200,
    "patch vector",
  );
  assert.deepEqual(patchedVector.embeddings, [0, 0.5, 0.5]);
  const badPatch = expect(
    await request("PATCH", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v2", {
      data: { embeddings: [0, 1] },
    }),
    400,
    "patch with a short vector",
  );
  assert.equal(badPatch.type, "document_invalid_structure");
  // Restore the original vector for the distance matrix below.
  expect(
    await request("PATCH", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v2", {
      data: { embeddings: [0, 1, 0] },
    }),
    200,
    "restore v2",
  );
  passed("document_patch");

  let upserted = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5", {
      data: { embeddings: [0, 0, 1], metadata: { type: "d", rank: 5 } },
    }),
    200,
    "upsert create",
  );
  assert.equal(upserted.$id, "v5");
  assert.deepEqual(upserted.embeddings, [0, 0, 1]);
  upserted = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5", {
      data: { embeddings: [0, 0, 2] },
    }),
    200,
    "upsert update",
  );
  assert.deepEqual(upserted.embeddings, [0, 0, 2]);
  assert.deepEqual(upserted.metadata, { type: "d", rank: 5 }, "upsert keeps omitted attributes");
  const badUpsert = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5", {
      data: { embeddings: [0, 0] },
    }),
    400,
    "upsert with a short vector",
  );
  assert.equal(badUpsert.type, "document_invalid_structure");
  passed("document_upsert");

  const bulk = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", {
      documents: [
        { $id: "b1", data: { embeddings: [1, 1, 0], metadata: { type: "bulk" } } },
        { $id: "b2", data: { embeddings: [0, 1, 1], metadata: { type: "bulk" } } },
      ],
    }),
    200,
    "bulk upsert",
  );
  assert.equal(bulk.length, 2);
  assert.deepEqual(
    bulk.map((document) => document.$id),
    ["b1", "b2"],
  );
  const bulkList = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("equal", "metadata.type", ["bulk"])],
    }),
    200,
    "bulk upsert list",
  );
  assert.equal(bulkList.total, 2);
  expect(
    await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("equal", "metadata.type", ["bulk"])],
    }),
    204,
    "bulk delete",
  );
  const afterBulkDelete = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("equal", "metadata.type", ["bulk"])],
    }),
    200,
    "bulk delete list",
  );
  assert.equal(afterBulkDelete.total, 0);
  passed("document_bulk");

  expect(
    await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5"),
    204,
    "delete v5",
  );
  const gone = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5"),
    404,
    "deleted document",
  );
  assert.equal(gone.type, "document_not_found");
  const goneTwice = expect(
    await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v5"),
    404,
    "delete twice",
  );
  assert.equal(goneTwice.type, "document_not_found");
  passed("document_delete");

  // -------------------------------------------------------------------
  // Vector similarity queries.
  // -------------------------------------------------------------------
  const query3 = [1, 0, 0];
  const ordered = async (method, extra = []) => {
    const body = expect(
      await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
        query: [q(method, "embeddings", [[...query3]]), ...extra],
      }),
      200,
      method,
    );
    return body;
  };

  let plain = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents"),
    200,
    "plain list",
  );
  assert.equal(plain.total, 4);
  assert.ok(plain.documents.every((document) => document.$distance === undefined));
  passed("plain_list_has_no_distance");

  // Cosine distance: 1 - dot/(|a||b|). v1 and v4 share a direction, so both
  // are exactly 0; `orderAsc("$id")` breaks that tie deterministically after
  // the distance because a vector read orders ascending by distance first.
  let result = await ordered("vectorCosine", [q("orderAsc", "$id")]);
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v1", "v4", "v3", "v2"],
  );
  close(result.documents[0].$distance, 0, "cosine v1");
  close(result.documents[1].$distance, 0, "cosine v4");
  close(result.documents[2].$distance, 1 - 0.5 / Math.sqrt(0.5), "cosine v3");
  close(result.documents[3].$distance, 1, "cosine v2");
  assert.ok(result.documents.every((document) => typeof document.$distance === "number"));
  passed("query_cosine");

  // Dot product is pgvector's negative inner product, so the largest dot
  // product comes first: v4 (-2), v1 (-1), v3 (-0.5), v2 (0).
  result = await ordered("vectorDot");
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v4", "v1", "v3", "v2"],
  );
  close(result.documents[0].$distance, -2, "dot v4");
  close(result.documents[1].$distance, -1, "dot v1");
  close(result.documents[2].$distance, -0.5, "dot v3");
  close(result.documents[3].$distance, 0, "dot v2");
  passed("query_dot");

  // Euclidean distance: v1 (0), v3 (sqrt 0.5), v4 (1), v2 (sqrt 2).
  result = await ordered("vectorEuclidean");
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v1", "v3", "v4", "v2"],
  );
  close(result.documents[0].$distance, 0, "euclidean v1");
  close(result.documents[1].$distance, Math.sqrt(0.5), "euclidean v3");
  close(result.documents[2].$distance, 1, "euclidean v4");
  close(result.documents[3].$distance, Math.sqrt(2), "euclidean v2");
  passed("query_euclidean");

  // The vector query works with no HNSW index (the exact-scan fallback); the
  // metric does not need a matching index.
  expect(await request("DELETE", "/v1/vectorsdb/vectors-shop/collections/metrics/indexes/by_euclidean"), 204, "drop hnsw");
  await settleDeleted("vectors-shop", "metrics", "by_euclidean");
  result = await ordered("vectorEuclidean");
  assert.equal(result.documents[0].$id, "v1", "the scan answers without an index");
  passed("query_without_index");

  // limit/offset cut the distance-ordered page; total counts every eligible
  // document.
  result = await ordered("vectorDot", [q("limit", "", [2])]);
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v4", "v1"],
  );
  assert.equal(result.total, 4);
  result = await ordered("vectorDot", [q("offset", "", [1]), q("limit", "", [2])]);
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v1", "v3"],
  );
  assert.equal(result.total, 4);
  passed("query_limit_offset");

  // A filter narrows the candidate set before the distance ordering.
  result = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("vectorCosine", "embeddings", [[...query3]]), q("equal", "metadata.type", ["a"])],
    }),
    200,
    "vector + filter",
  );
  assert.deepEqual(
    result.documents.map((document) => document.$id),
    ["v1", "v3"],
  );
  assert.equal(result.total, 2);
  passed("query_with_filter");

  const rejections = [
    [
      "short_query_vector",
      [q("vectorCosine", "embeddings", [[1, 0]])],
    ],
    [
      "long_query_vector",
      [q("vectorCosine", "embeddings", [[1, 0, 0, 0]])],
    ],
    [
      "non_vector_attribute",
      [q("vectorCosine", "metadata", [[1, 0, 0]])],
    ],
    [
      "malformed_values",
      [q("vectorCosine", "embeddings", ["1,0,0"])],
    ],
    [
      "two_vectors",
      [q("vectorCosine", "embeddings", [[1, 0, 0]]), q("vectorDot", "embeddings", [[1, 0, 0]])],
    ],
    [
      "vector_with_count",
      [q("vectorCosine", "embeddings", [[1, 0, 0]]), q("count", "*", [], "total")],
    ],
    [
      "vector_with_group_by",
      [q("vectorCosine", "embeddings", [[1, 0, 0]]), q("groupBy", "", ["metadata.type"])],
    ],
    [
      "vector_with_distinct",
      [q("vectorCosine", "embeddings", [[1, 0, 0]]), q("distinct")],
    ],
    [
      "unknown_vector_attribute",
      [q("vectorCosine", "absent", [[1, 0, 0]])],
    ],
  ];
  for (const [label, query] of rejections) {
    const rejected = expect(
      await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, { query }),
      400,
      label,
    );
    assert.equal(rejected.type, "general_query_invalid", `${label}: ${rejected.message}`);
  }
  passed("query_validation");

  const cursor = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("vectorCosine", "embeddings", [[...query3]]), q("cursorAfter", "$id", ["v1"])],
    }),
    501,
    "vector + cursor",
  );
  assert.equal(cursor.type, "general_query_unsupported");
  const orderVector = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", undefined, {
      query: [q("orderVectorDistance", "embeddings", [[...query3]])],
    }),
    501,
    "orderVectorDistance",
  );
  assert.equal(orderVector.type, "general_query_unsupported");
  const single = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v1", undefined, {
      query: [q("vectorCosine", "embeddings", [[...query3]])],
    }),
    400,
    "vector on a single document",
  );
  assert.equal(single.type, "general_query_invalid");
  assert.match(single.message, /apply to a list, not a single record/);
  passed("query_unsupported_shapes");

  // -------------------------------------------------------------------
  // Isolation: collections, databases and projects with identical IDs.
  // -------------------------------------------------------------------
  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/other/documents", {
      documentId: "v1",
      data: { embeddings: [1, 1], metadata: { type: "other" } },
    }),
    201,
    "same id in another collection",
  );
  let isolated = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v1"),
    200,
    "metrics v1",
  );
  assert.deepEqual(isolated.embeddings, [1, 0, 0]);
  assert.deepEqual(isolated.metadata, { type: "a", rank: 1 });
  isolated = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/other/documents/v1"),
    200,
    "other v1",
  );
  assert.deepEqual(isolated.embeddings, [1, 1]);
  isolated = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/other/documents", undefined, {
      query: [q("vectorCosine", "embeddings", [[1, 1]])],
    }),
    200,
    "other vector query",
  );
  assert.equal(isolated.total, 1);
  assert.equal(isolated.documents[0].$id, "v1");
  assert.equal(isolated.documents[0].$distance, 0);
  passed("collection_isolation");

  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop-b/collections/metrics/documents", {
      documentId: "v1",
      data: { embeddings: [0, 1, 0], metadata: { type: "database-b" } },
    }),
    201,
    "same id in another database",
  );
  const databaseB = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop-b/collections/metrics/documents/v1"),
    200,
    "database-b v1",
  );
  assert.deepEqual(databaseB.embeddings, [0, 1, 0]);
  isolated = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v1"),
    200,
    "metrics v1 after database-b write",
  );
  assert.deepEqual(isolated.embeddings, [1, 0, 0]);
  passed("database_isolation");

  // The other project owns the same identifiers; each key only sees its own.
  expect(
    await request("POST", "/v1/vectorsdb", { databaseId: "vectors-shop", name: "Other project shop" }, {
      project: otherProject,
      key: otherKey,
    }),
    201,
    "other project database",
  );
  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", {
      collectionId: "metrics",
      name: "Other project metrics",
      dimension: 2,
    }, { project: otherProject, key: otherKey }),
    201,
    "other project collection",
  );
  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", {
      documentId: "v1",
      data: { embeddings: [0.25, 0.75], metadata: { type: "other-project" } },
    }, { project: otherProject, key: otherKey }),
    201,
    "other project document",
  );
  const otherProjectDocument = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v1", undefined, {
      project: otherProject,
      key: otherKey,
    }),
    200,
    "other project v1",
  );
  assert.deepEqual(otherProjectDocument.embeddings, [0.25, 0.75]);
  const ownDocument = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/v1"),
    200,
    "own v1 after other project write",
  );
  assert.deepEqual(ownDocument.embeddings, [1, 0, 0]);
  const crossProjectRead = expect(
    await request("PUT", "/v1/vectorsdb/vectors-shop/collections/metrics/documents/leak", {
      data: { embeddings: [1, 0, 0] },
    }, { key: otherKey }),
    401,
    "another project key",
  );
  assert.equal(crossProjectRead.type, "user_unauthorized");
  const crossProjectWrite = expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections/metrics/documents", {
      documentId: "leak",
      data: { embeddings: [1, 0, 0] },
    }, { project: otherProject, key }),
    401,
    "own key on another project",
  );
  assert.equal(crossProjectWrite.type, "user_unauthorized");
  passed("project_isolation");

  // -------------------------------------------------------------------
  // Embeddings: deterministic local provider, end to end.
  // -------------------------------------------------------------------
  const texts = [
    "Appwrite helps developers build applications.",
    "Find documents with semantic search.",
  ];
  let embedded = expect(
    await request("POST", "/v1/embeddings/text", { model: "all-minilm", texts }),
    200,
    "local embeddings",
  );
  assert.equal(embedded.total, 2);
  assert.equal(embedded.embeddings.length, 2);
  for (const [index, entry] of embedded.embeddings.entries()) {
    assert.deepEqual(Object.keys(entry), ["model", "dimension", "embedding", "error"]);
    assert.equal(entry.model, "all-minilm");
    assert.equal(entry.dimension, 384);
    assert.equal(entry.error, "");
    assert.equal(entry.embedding.length, 384);
    assert.ok(entry.embedding.every((value) => typeof value === "number" && Number.isFinite(value)));
    if (index === 1) {
      assert.notDeepEqual(entry.embedding, embedded.embeddings[0].embedding);
    }
  }
  const repeated = expect(
    await request("POST", "/v1/embeddings/text", { model: "all-minilm", texts: [texts[0]] }),
    200,
    "repeated local embedding",
  );
  assert.deepEqual(repeated.embeddings[0].embedding, embedded.embeddings[0].embedding, "local provider is deterministic");
  const empty = expect(await request("POST", "/v1/embeddings/text", { texts: [] }), 200, "empty embeddings");
  assert.deepEqual(empty, { total: 0, embeddings: [] });
  const invalid = expect(
    await request("POST", "/v1/embeddings/text", { model: "bge-small", texts: ["hello"] }),
    400,
    "unsupported model",
  );
  assert.equal(invalid.type, "general_argument_invalid");
  passed("embeddings_local_provider");

  expect(
    await request("POST", "/v1/vectorsdb/vectors-shop/collections", {
      collectionId: "texts",
      name: "Text embeddings",
      dimension: 384,
    }),
    201,
    "embeddings collection",
  );
  for (const [index, text] of texts.entries()) {
    expect(
      await request("POST", "/v1/vectorsdb/vectors-shop/collections/texts/documents", {
        documentId: `text-${index}`,
        data: { embeddings: embedded.embeddings[index].embedding, metadata: { text } },
      }),
      201,
      `write embedding ${index}`,
    );
  }
  result = expect(
    await request("GET", "/v1/vectorsdb/vectors-shop/collections/texts/documents", undefined, {
      query: [q("vectorCosine", "embeddings", [embedded.embeddings[0].embedding])],
    }),
    200,
    "search with the embedding",
  );
  assert.equal(result.total, 2);
  assert.equal(result.documents[0].$id, "text-0", "the embedded text is its own nearest neighbour");
  close(result.documents[0].$distance, 0, "self distance");
  assert.ok(result.documents[1].$distance > result.documents[0].$distance);
  passed("embeddings_to_vector_search");

  await runtime.dispose();
  runtime = null;

  // An unsupported provider name must not silently fall back to the remote
  // default: the route answers an explicit 501 naming the setting.
  const absent = await boot({
    _APP_EMBEDDING_PROVIDER: "workers-ai",
    _APP_EMBEDDING_ENDPOINT: "http://embedding.test/embed",
  });
  runtime = absent.runtime;
  const absentResponse = await request("POST", "/v1/embeddings/text", { texts: ["hello"] });
  assert.equal(absentResponse.status, 501, absentResponse.text);
  assert.equal(absentResponse.body.type, "general_service_unsupported");
  assert.match(absentResponse.body.message, /workers-ai/);
  assert.match(absentResponse.body.message, /_APP_EMBEDDING_PROVIDER/);
  await runtime.dispose();
  runtime = null;
  passed("embeddings_absent_provider_501");

  // A configured provider that fails produces 503, never fabricated vectors.
  const providerCalls = [];
  let providerMode = "ok";
  const configured = await boot(
    { _APP_EMBEDDING_PROVIDER: "appwrite", _APP_EMBEDDING_ENDPOINT: "http://embedding.test/embed" },
    async (outbound) => {
      const payload = await outbound.json();
      providerCalls.push({ url: outbound.url, payload });
      const json = (body, status = 200) =>
        new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
      if (providerMode === "error") {
        return json({ error: { type: "internal_error", message: "model failed" } }, 500);
      }
      if (providerMode === "short") {
        return json({ embeddings: [[0.1, 0.2, 0.3]] });
      }
      return json({ embeddings: payload.texts.map(() => [0.1, 0.2, 0.3]) });
    },
  );
  runtime = configured.runtime;
  const configuredResponse = await request("POST", "/v1/embeddings/text", { texts: ["hello", "world"] });
  assert.equal(configuredResponse.status, 200, configuredResponse.text);
  assert.deepEqual(providerCalls.at(-1).payload, { model: "nomic-embed-text", texts: ["hello", "world"] });
  assert.deepEqual(configuredResponse.body.embeddings.map((entry) => entry.embedding), [
    [0.1, 0.2, 0.3],
    [0.1, 0.2, 0.3],
  ]);
  providerMode = "short";
  const before = providerCalls.length;
  const mismatchedCount = await request("POST", "/v1/embeddings/text", { texts: ["one", "two"] });
  assert.equal(mismatchedCount.status, 503, mismatchedCount.text);
  assert.equal(mismatchedCount.body.type, "general_embedding_unavailable");
  assert.equal(mismatchedCount.body.embeddings, undefined);
  assert.ok(providerCalls.length > before, "the count mismatch is retried like a failed batch");
  providerMode = "error";
  const failedProvider = await request("POST", "/v1/embeddings/text", { texts: ["three"] });
  assert.equal(failedProvider.status, 503, failedProvider.text);
  assert.equal(failedProvider.body.type, "general_embedding_unavailable");
  assert.equal(failedProvider.text.includes("model failed"), false, "provider errors are not echoed");
  await runtime.dispose();
  runtime = null;
  passed("embeddings_configured_provider");

  process.stdout.write(
    JSON.stringify({ suite: "vectorsdb-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} catch (error) {
  if (scenarios.at(-1)?.status !== "failed") {
    fail(scenarios.at(-1)?.id?.replace("vectorsdb-proof:", "") ?? "unexpected_error");
  }
  throw error;
} finally {
  if (runtime) {
    await runtime.dispose();
  }
}