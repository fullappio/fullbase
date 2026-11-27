// Databases catalog and schema proof.
//
// Covers the catalog writes (`crates/fullboard/worker/src/catalog_writes.rs`),
// the attribute/index definitions they validate
// (`crates/fullboard/worker/src/catalog_writes/schema.rs`) and the schema
// listings (`crates/fullboard/worker/src/collections.rs`,
// `crates/fullboard/worker/src/catalog_page.rs`).
//
// The proof boots the Worker over a fresh local D1 state, applies every
// migration, seeds two isolated projects and drives the REST routes:
//
//   * database create/get/update/list/delete for Legacy, TablesDB,
//     DocumentsDB and VectorsDB;
//   * collection/table create with every inline attribute type, defaults,
//     required/array flags and the five index types;
//   * index validation failures and the deletion of an indexed attribute (never refused);
//   * attribute and index listing shapes, totals, limit/offset and cursors;
//   * collection `purge`, database-delete cleanup of cached lists, record
//     relations and rows, and re-creation with the same identifiers;
//   * project isolation on the same database/collection identifiers;
//   * VectorsDB `enabled` and `dimension` update semantics, the required
//     `name` on DocumentsDB/VectorsDB updates and the VectorsDB create answer
//     (the metadata row only: no attributes, indexes or row bytes yet);
//   * `bytesMax`/`bytesUsed` from the reference `addRowBytesInfo()`: the
//     PostgreSQL project adapter's 65535-byte document limit and
//     `SQL::getAttributeWidth()` over every attribute type, a relationship and
//     an array (utopia-php/database 10.1.4), on create, get, list and update;
//   * inline index `lengths` as `Database::casting()` returns them: 0 for
//     every empty length of an index sent in the collection create body.
//
// Schema jobs are announced through the EVENTS producer. This proof has no
// queue consumer, so it settles the pending job deterministically after each
// 202 (marking the definition available or removing the deleted row), exactly
// as a successful `schema_writes::apply` would.
//
// Run after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/catalog-schema-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-catalog-proof-state

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory, migrationsArgument] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node catalog-schema-proof.mjs <worker bundle directory> <local D1 persistence directory> [migrations directory]",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "parity-catalog-schema";
const other = "parity-catalog-schema-b";
const key = "standard_synthetic_catalog_schema";
const readKey = "standard_synthetic_catalog_schema_read";
const vectorKey = "standard_synthetic_catalog_schema_vector";
const columnsKey = "standard_synthetic_catalog_schema_columns";
const digest = createHash("sha256").update(key).digest("hex");
const readDigest = createHash("sha256").update(readKey).digest("hex");
const vectorDigest = createHash("sha256").update(vectorKey).digest("hex");
const columnsDigest = createHash("sha256").update(columnsKey).digest("hex");
const readScopes = ["databases.read", "collections.read"];
const legacyScopes = [
  "databases.read",
  "databases.write",
  "collections.read",
  "collections.write",
  "tables.read",
  "tables.write",
  "columns.read",
  "columns.write",
  "indexes.read",
  "indexes.write",
  "documents.read",
  "documents.write",
  "rows.read",
  "rows.write",
  "documentsdb.read",
  "documentsdb.write",
  "documentsdb.collections.read",
  "documentsdb.collections.write",
  "documentsdb.indexes.read",
  "documentsdb.indexes.write",
  "vectorsdb.read",
  "vectorsdb.write",
  "vectorsdb.collections.read",
  "vectorsdb.collections.write",
  "vectorsdb.indexes.read",
  "vectorsdb.indexes.write",
];
const vectorScopes = ["vectorsdb.read", "vectorsdb.write", "vectorsdb.collections.read", "vectorsdb.collections.write"];

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "catalog-schema-proof:" + scenario, status: "passed" });

rmSync(dataDirectory, { recursive: true, force: true });
mkdirSync(dataDirectory, { recursive: true });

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
    queueProducers: { EVENTS: "catalog-schema-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", APP_STORAGE_ANTIVIRUS: "disabled" },
  }),
);

/**
 * Split a migration file into single statements. D1's `exec` rejects the
 * multi-statement files generated for Wrangler here, and triggers contain
 * semicolons between BEGIN and END, so flush on the closing `END;` line.
 */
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

try {
  const db = await runtime.getD1Database("PLATFORM");
  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  const first = async (sql, ...values) => statement(sql, ...values).first();

  const migrationsDirectory = resolve(
    migrationsArgument ?? new URL("../../worker/migrations", import.meta.url).pathname,
  );
  for (const file of readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort()) {
    const statements = splitStatements(readFileSync(resolve(migrationsDirectory, file), "utf8"));
    for (const [index, sql] of statements.entries()) {
      try {
        await db.prepare(sql).run();
      } catch (error) {
        throw new Error(`migration ${file} statement ${index + 1} failed: ${error}\n${sql.slice(0, 400)}`);
      }
    }
  }

  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?), (?)", project, other),
    statement(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?), (?,?,?), (?,?,?), (?,?,?), (?,?,?)",
      project,
      digest,
      JSON.stringify(legacyScopes),
      project,
      readDigest,
      JSON.stringify(readScopes),
      project,
      vectorDigest,
      JSON.stringify(vectorScopes),
      project,
      columnsDigest,
      JSON.stringify(["tables.read", "columns.write"]),
      other,
      digest,
      JSON.stringify(legacyScopes),
    ),
  ]);

  async function request(method, path, body, options = {}) {
    const headers = {
      "x-appwrite-project": options.project ?? project,
      "x-appwrite-key": options.key ?? key,
    };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  }

  function expect(result, status, label) {
    assert.equal(result.status, status, `${label}: ${result.status} ${JSON.stringify(result.body)}`);
    return result.body;
  }

  const byKey = (entries, keyName) => {
    const found = (entries ?? []).find((entry) => entry.key === keyName);
    assert.ok(found, `missing ${keyName} in ${JSON.stringify(entries)}`);
    return found;
  };

  /** Complete a pending schema create the way a successful worker would. */
  async function settleAvailable(databaseId, collectionId, kind, keyName) {
    await db.batch([
      statement(
        `UPDATE platform_collection_schema
           SET definition = json_set(definition, '$.status', 'available'),
               validation = CASE WHEN validation IS NOT NULL
                 THEN json_set(validation, '$.status', 'available') END
         WHERE project_id=? AND database_id=? AND collection_id=? AND kind=? AND key=?`,
        project,
        databaseId,
        collectionId,
        kind,
        keyName,
      ),
      statement(
        "DELETE FROM platform_schema_jobs WHERE project_id=? AND database_id=? AND collection_id=? AND kind=? AND key=?",
        project,
        databaseId,
        collectionId,
        kind,
        keyName,
      ),
    ]);
  }

  /** Complete a pending schema delete the way a successful worker would. */
  async function settleDeleted(databaseId, collectionId, kind, keyName) {
    await db.batch([
      statement(
        "DELETE FROM platform_collection_schema WHERE project_id=? AND database_id=? AND collection_id=? AND kind=? AND key=?",
        project,
        databaseId,
        collectionId,
        kind,
        keyName,
      ),
      statement(
        "DELETE FROM platform_schema_jobs WHERE project_id=? AND database_id=? AND collection_id=? AND kind=? AND key=?",
        project,
        databaseId,
        collectionId,
        kind,
        keyName,
      ),
    ]);
  }

  // ---------------------------------------------------------------------
  // Database create/get/update/list and isolation.
  // ---------------------------------------------------------------------
  let database = expect(
    await request("POST", "/v1/databases", {
      databaseId: "catalog-db",
      name: "Catalog database",
      description: "catalog proof",
    }),
    201,
    "database create",
  );
  assert.equal(database.$id, "catalog-db");
  assert.equal(database.type, "legacy");
  assert.equal(database.status, "ready");
  assert.equal(database.enabled, true);
  assert.equal(database.name, "Catalog database");
  passed("database_create");

  database = expect(await request("GET", "/v1/databases/catalog-db"), 200, "database get");
  assert.equal(database.description, "catalog proof");
  passed("database_get");

  database = expect(
    await request("PUT", "/v1/databases/catalog-db", { enabled: false, description: "disabled" }),
    200,
    "database update",
  );
  assert.equal(database.enabled, false);
  assert.equal(database.description, "disabled");
  assert.equal(database.name, "Catalog database");
  passed("database_update_enabled");

  const duplicateDatabase = expect(
    await request("POST", "/v1/databases", { databaseId: "catalog-db", name: "Again" }),
    409,
    "database duplicate",
  );
  assert.equal(duplicateDatabase.type, "database_already_exists");
  passed("database_duplicate_409");

  const emptyName = expect(
    await request("POST", "/v1/databases", { databaseId: "empty-name-db", name: "" }),
    201,
    "database empty name",
  );
  assert.equal(emptyName.name, "");
  passed("database_empty_name");

  // The same database identifier lives independently in the second project.
  const otherProject = expect(
    await request(
      "POST",
      "/v1/databases",
      { databaseId: "catalog-db", name: "Other tenant" },
      { project: other },
    ),
    201,
    "database create other project",
  );
  assert.equal(otherProject.name, "Other tenant");
  assert.equal((await request("GET", "/v1/databases/catalog-db")).body.name, "Catalog database");
  assert.equal(
    (await request("GET", "/v1/databases/catalog-db", undefined, { project: other })).body.name,
    "Other tenant",
  );
  const isolatedList = expect(await request("GET", "/v1/databases", undefined, { project: other }), 200, "list other");
  assert.equal(isolatedList.total, 1);
  passed("database_project_isolation");

  for (const id of ["page-a", "page-b", "page-c"]) {
    expect(await request("POST", "/v1/databases", { databaseId: id, name: id }), 201, "database page create");
  }
  const page = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22orderAsc%22%2C%22attribute%22%3A%22%24id%22%7D&queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D",
    ),
    200,
    "database page",
  );
  assert.equal(page.total, 5);
  assert.deepEqual(page.databases.map((item) => item.$id), ["catalog-db", "empty-name-db"]);
  const after = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22orderAsc%22%2C%22attribute%22%3A%22%24id%22%7D&queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D&queries%5B%5D=%7B%22method%22%3A%22cursorAfter%22%2C%22values%22%3A%5B%22catalog-db%22%5D%7D",
    ),
    200,
    "database cursor after",
  );
  assert.deepEqual(after.databases.map((item) => item.$id), ["empty-name-db", "page-a"]);
  const before = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22orderAsc%22%2C%22attribute%22%3A%22%24id%22%7D&queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D&queries%5B%5D=%7B%22method%22%3A%22cursorBefore%22%2C%22values%22%3A%5B%22page-c%22%5D%7D",
    ),
    200,
    "database cursor before",
  );
  assert.deepEqual(before.databases.map((item) => item.$id), ["page-a", "page-b"]);
  const offset = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22orderAsc%22%2C%22attribute%22%3A%22%24id%22%7D&queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D&queries%5B%5D=%7B%22method%22%3A%22offset%22%2C%22values%22%3A%5B2%5D%7D",
    ),
    200,
    "database offset",
  );
  assert.deepEqual(offset.databases.map((item) => item.$id), ["page-a", "page-b"]);
  assert.equal(offset.total, 5);
  const noTotal = expect(
    await request("GET", "/v1/databases?total=false&queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D"),
    200,
    "database total false",
  );
  assert.equal(noTotal.total, 0);
  assert.equal(noTotal.databases.length, 2);
  const missingCursor = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22cursorAfter%22%2C%22values%22%3A%5B%22absent%22%5D%7D",
    ),
    400,
    "database cursor missing",
  );
  assert.equal(missingCursor.type, "general_cursor_not_found");
  const excessiveLimit = expect(
    await request(
      "GET",
      "/v1/databases?queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B5001%5D%7D",
    ),
    400,
    "database limit above count cap",
  );
  assert.equal(excessiveLimit.type, "general_query_invalid");
  passed("database_pagination_cursors");

  // ---------------------------------------------------------------------
  // Collection with every inline attribute type and index type.
  // ---------------------------------------------------------------------
  const attributes = [
    { key: "plain", type: "string", size: 64 },
    { key: "short", type: "varchar", size: 32 },
    { key: "body", type: "text" },
    { key: "medium", type: "mediumtext" },
    { key: "long", type: "longtext" },
    { key: "count", type: "integer", min: 0, max: 10, default: 1 },
    { key: "big", type: "bigint", min: 0, max: 100 },
    { key: "ratio", type: "double", min: 0.0, max: 1.0, default: 0.5 },
    { key: "active", type: "boolean", default: true },
    { key: "when", type: "datetime" },
    { key: "mail", type: "email", default: "proof@example.com" },
    { key: "state", type: "enum", elements: ["on", "off"], default: "on" },
    { key: "address", type: "ip", default: "127.0.0.1" },
    { key: "site", type: "url", default: "https://example.com/path" },
    { key: "point", type: "point" },
    { key: "line", type: "linestring" },
    { key: "area", type: "polygon" },
    { key: "tags", type: "string", size: 20, array: true },
    { key: "secret", type: "string", size: 200, filters: ["encrypt"] },
  ];
  const indexes = [
    { key: "by-plain", type: "key", attributes: ["plain"], orders: ["ASC"], lengths: [null] },
    { key: "unique-state", type: "unique", attributes: ["state"] },
    { key: "search-body", type: "fulltext", attributes: ["body"] },
    { key: "by-point", type: "spatial", attributes: ["point"] },
    { key: "trigram-plain", type: "trigram", attributes: ["plain"] },
  ];
  const collection = expect(
    await request("POST", "/v1/databases/catalog-db/collections", {
      collectionId: "all-types",
      name: "All types",
      documentSecurity: true,
      attributes,
      indexes,
    }),
    201,
    "collection create",
  );
  assert.equal(collection.$id, "all-types");
  assert.equal(collection.documentSecurity, true);
  assert.equal(collection.enabled, true);
  assert.equal(collection.attributes.length, attributes.length);
  assert.equal(collection.indexes.length, indexes.length);
  assert.equal(byKey(collection.attributes, "plain").size, 64);
  assert.equal(byKey(collection.attributes, "count").default, 1);
  assert.equal(byKey(collection.attributes, "ratio").default, 0.5);
  assert.equal(byKey(collection.attributes, "active").default, true);
  assert.equal(byKey(collection.attributes, "mail").default, "proof@example.com");
  assert.deepEqual(byKey(collection.attributes, "state").elements, ["on", "off"]);
  assert.equal(byKey(collection.attributes, "site").default, "https://example.com/path");
  assert.equal(byKey(collection.attributes, "tags").array, true);
  assert.equal(byKey(collection.attributes, "secret").encrypt, true);
  // The reference string attribute model prints `encrypt` and has no `filters` field.
  assert.equal(Object.hasOwn(byKey(collection.attributes, "secret"), "filters"), false);
  assert.equal(byKey(collection.attributes, "plain").encrypt, false);
  assert.deepEqual(byKey(collection.indexes, "by-point").attributes, ["point"]);
  assert.equal(byKey(collection.indexes, "trigram-plain").type, "trigram");
  passed("collection_create_all_attribute_types");

  // Reference row width: 1067 bytes of internal columns, then per attribute
  // string(64) 257, varchar(32) 129, text/mediumtext/longtext 20 each,
  // integer in INT32 range 4, bigint 8, double 8, boolean 1, datetime 7,
  // email(254) 1017, enum(255) 1021, ip(39) 157, url(2000) 8002, point 32,
  // linestring/polygon 20 each, a string array 20 and string(200) 801.
  const allTypesBytes = 1067 + 257 + 129 + 20 * 3 + 4 + 8 + 8 + 1 + 7 + 1017 + 1021 + 157 + 8002 + 32 + 20 * 2 + 20 + 801;
  assert.equal(allTypesBytes, 12631);
  assert.equal(collection.bytesMax, 65535);
  assert.equal(collection.bytesUsed, allTypesBytes);
  passed("collection_create_row_bytes");

  // An empty length is stored as null and cast to 0 by the reference; a
  // given length stays as sent.
  assert.deepEqual(byKey(collection.indexes, "by-plain").lengths, [0]);
  assert.deepEqual(byKey(collection.indexes, "unique-state").lengths, [0]);
  assert.deepEqual(byKey(collection.indexes, "by-point").lengths, [0]);
  passed("inline_index_lengths_cast");

  const revision = async () =>
    (
      await first(
        "SELECT schema_revision AS revision FROM platform_collection_catalog WHERE project_id=? AND database_id='catalog-db' AND id='all-types'",
        project,
      )
    ).revision;
  const revisionAfterCreate = await revision();
  const readCollection = expect(await request("GET", "/v1/databases/catalog-db/collections/all-types"), 200, "collection get");
  assert.equal(readCollection.attributes.length, attributes.length);
  assert.equal(byKey(readCollection.attributes, "point").type, "point");
  assert.equal(byKey(readCollection.attributes, "line").type, "linestring");
  assert.equal(byKey(readCollection.attributes, "area").type, "polygon");
  assert.equal(byKey(readCollection.indexes, "search-body").type, "fulltext");
  assert.equal(readCollection.bytesMax, 65535);
  assert.equal(readCollection.bytesUsed, allTypesBytes);
  assert.deepEqual(byKey(readCollection.indexes, "by-plain").lengths, [0]);
  const listedCollection = byKey(
    (expect(await request("GET", "/v1/databases/catalog-db/collections"), 200, "collection list").collections ?? []).map(
      (item) => ({ ...item, key: item.$id }),
    ),
    "all-types",
  );
  assert.equal(listedCollection.bytesMax, 65535);
  assert.equal(listedCollection.bytesUsed, allTypesBytes);
  passed("collection_get_spatial_and_specialized");

  const oneAttribute = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/attributes/plain"),
    200,
    "attribute get",
  );
  assert.equal(oneAttribute.type, "string");
  assert.equal(oneAttribute.size, 64);
  const oneIndex = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/indexes/by-point"),
    200,
    "index get",
  );
  assert.equal(oneIndex.type, "spatial");
  assert.deepEqual(oneIndex.attributes, ["point"]);
  passed("attribute_index_get_shapes");

  const attributeList = expect(
    await request(
      "GET",
      "/v1/databases/catalog-db/collections/all-types/attributes?queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B3%5D%7D",
    ),
    200,
    "attribute list",
  );
  assert.equal(attributeList.total, attributes.length);
  assert.deepEqual(attributeList.attributes.slice(0, 2).map((item) => item.key), ["plain", "short"]);
  const attributeCursor = expect(
    await request(
      "GET",
      "/v1/databases/catalog-db/collections/all-types/attributes?queries%5B%5D=%7B%22method%22%3A%22limit%22%2C%22values%22%3A%5B2%5D%7D&queries%5B%5D=%7B%22method%22%3A%22cursorAfter%22%2C%22values%22%3A%5B%22plain%22%5D%7D",
    ),
    200,
    "attribute cursor",
  );
  assert.deepEqual(attributeCursor.attributes.map((item) => item.key), ["short", "body"]);
  const indexList = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/indexes"), 200, "index list",
  );
  assert.equal(indexList.total, indexes.length);
  assert.deepEqual(indexList.indexes.map((item) => item.type), [
    "key",
    "unique",
    "fulltext",
    "spatial",
    "trigram",
  ]);
  passed("schema_listing_pagination_cursors");

  // ---------------------------------------------------------------------
  // Validation failures leave no collection and no event behind.
  // ---------------------------------------------------------------------
  async function rejectedCollection(id, payload, type) {
    const result = await request("POST", "/v1/databases/catalog-db/collections", { collectionId: id, ...payload });
    assert.equal(result.status, 400, `${id}: ${JSON.stringify(result.body)}`);
    assert.equal(result.body.type, type, `${id}: ${JSON.stringify(result.body)}`);
    const row = await first(
      "SELECT id FROM platform_collection_catalog WHERE project_id=? AND database_id='catalog-db' AND id=?",
      project,
      id,
    );
    assert.equal(row, null, `${id} was partially created`);
    const event = await first(
      "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND audit_event='collection.create' AND audit_resource LIKE ?",
      project,
      `%${id}`,
    );
    assert.equal(event.total, 0, `${id} emitted a create event`);
  }

  await rejectedCollection("bad-type", { name: "Bad type", attributes: [{ key: "x", type: "nonsense" }] }, "general_argument_invalid");
  await rejectedCollection(
    "bad-index",
    {
      name: "Bad index",
      attributes: [{ key: "tag", type: "string", size: 10 }],
      indexes: [{ key: "by-tag", type: "key", attributes: ["missing"] }],
    },
    "index_invalid",
  );
  await rejectedCollection(
    "bad-signed",
    { name: "Bad signed", attributes: [{ key: "x", type: "string", size: 10, signed: true }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "bad-min",
    { name: "Bad min", attributes: [{ key: "x", type: "string", size: 10, min: 1 }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "bad-size",
    { name: "Bad size", attributes: [{ key: "x", type: "string" }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "bad-enum",
    { name: "Bad enum", attributes: [{ key: "x", type: "enum", elements: ["a".repeat(37)] }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "bad-enum-default",
    { name: "Bad enum default", attributes: [{ key: "x", type: "enum", elements: ["a"], default: "b" }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "bad-relationship",
    { name: "Bad relationship", attributes: [{ key: "owner", type: "relationship" }] },
    "general_argument_invalid",
  );
  await rejectedCollection(
    "reserved-key",
    { name: "Reserved key", attributes: [{ key: "$id", type: "string", size: 10 }] },
    "general_argument_invalid",
  );
  const internalFilter = await request("POST", "/v1/databases/catalog-db/collections", {
    collectionId: "internal-filter",
    name: "Internal filter",
    attributes: [{ key: "name", type: "string", size: 128, filters: ["subQueryAttributes"] }],
  });
  assert.equal(internalFilter.status, 400, JSON.stringify(internalFilter.body));
  assert.equal(internalFilter.body.type, "general_argument_invalid");
  assert.equal(internalFilter.body.message, "Invalid filter for attribute 'name': subQueryAttributes");
  assert.equal(
    await first(
      "SELECT id FROM platform_collection_catalog WHERE project_id=? AND database_id='catalog-db' AND id='internal-filter'",
      project,
    ),
    null,
  );
  passed("collection_validation_atomic");
  passed("inline_reserved_key_and_internal_filter");

  const missingDatabase = expect(
    await request("POST", "/v1/databases/absent/collections", { collectionId: "x", name: "x" }),
    404,
    "missing database",
  );
  assert.equal(missingDatabase.type, "database_not_found");
  const missingName = expect(
    await request("POST", "/v1/databases", { databaseId: "no-name-db" }),
    400,
    "missing database name",
  );
  assert.equal(missingName.type, "general_argument_invalid");
  assert.equal(await first("SELECT id FROM platform_database_catalog WHERE project_id=? AND id='no-name-db'", project), null);
  const emptyCollectionName = expect(
    await request("POST", "/v1/databases/empty-name-db/collections", { collectionId: "empty-name", name: "" }),
    201,
    "collection empty name",
  );
  assert.equal(emptyCollectionName.name, "");
  const duplicateCollection = expect(
    await request("POST", "/v1/databases/catalog-db/collections", { collectionId: "all-types", name: "Again" }),
    409,
    "duplicate collection",
  );
  assert.equal(duplicateCollection.type, "collection_already_exists");
  const duplicateWinsOverSchema = expect(
    await request("POST", "/v1/databases/catalog-db/collections", {
      collectionId: "all-types",
      name: "Again",
      attributes: [{ key: "x", type: "nonsense" }],
    }),
    409,
    "duplicate before schema validation",
  );
  assert.equal(duplicateWinsOverSchema.type, "collection_already_exists");
  const missingDatabaseWinsOverSchema = expect(
    await request("POST", "/v1/databases/absent/collections", {
      collectionId: "x",
      name: "x",
      attributes: [{ key: "x", type: "nonsense" }],
    }),
    404,
    "missing database before schema validation",
  );
  assert.equal(missingDatabaseWinsOverSchema.type, "database_not_found");
  const invalidId = expect(
    await request("POST", "/v1/databases", { databaseId: "-invalid", name: "x" }),
    400,
    "invalid id",
  );
  assert.equal(invalidId.type, "general_argument_invalid");
  const wrongFamily = expect(await request("GET", "/v1/documentsdb/catalog-db"), 404, "wrong family");
  assert.equal(wrongFamily.type, "database_not_found");
  passed("catalog_error_shapes");

  // A read-only key and a key scoped to another family are refused.
  const readOnlyWrite = expect(
    await request("POST", "/v1/databases", { databaseId: "denied-db", name: "x" }, { key: readKey }),
    401,
    "read only key",
  );
  assert.equal(readOnlyWrite.type, "general_unauthorized_scope");
  const vectorWrite = expect(
    await request("POST", "/v1/databases", { databaseId: "denied-db", name: "x" }, { key: vectorKey }),
    401,
    "wrong family key",
  );
  assert.equal(vectorWrite.type, "general_unauthorized_scope");
  assert.equal(await first("SELECT id FROM platform_database_catalog WHERE project_id=? AND id='denied-db'", project), null);
  passed("catalog_scopes");

  // ---------------------------------------------------------------------
  // Table columns/indexes shape and dependency cycle.
  // ---------------------------------------------------------------------
  expect(
    await request("POST", "/v1/tablesdb", { databaseId: "catalog-tables", name: "Catalog tables" }),
    201,
    "tables database create",
  );
  const table = expect(
    await request("POST", "/v1/tablesdb/catalog-tables/tables", {
      tableId: "all-columns",
      name: "All columns",
      rowSecurity: true,
      columns: [
        { key: "plain", type: "string", size: 64 },
        { key: "loc", type: "point" },
        { key: "tags", type: "string", size: 20, array: true },
      ],
      indexes: [
        { key: "by-plain", type: "key", attributes: ["plain"] },
        { key: "by-loc", type: "spatial", attributes: ["loc"] },
      ],
    }),
    201,
    "table create",
  );
  assert.equal(table.$id, "all-columns");
  assert.equal(table.rowSecurity, true);
  assert.equal(table.columns.length, 3);
  assert.equal(table.indexes[0].columns[0], "plain");
  assert.equal(byKey(table.indexes, "by-loc").type, "spatial");
  // string(64) 257 + point 32 + string array 20 over the 1067 internal bytes.
  assert.equal(table.bytesMax, 65535);
  assert.equal(table.bytesUsed, 1067 + 257 + 32 + 20);
  const tableRead = expect(await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns"), 200, "table get");
  assert.equal(tableRead.bytesUsed, 1067 + 257 + 32 + 20);
  const tableColumns = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns/columns"), 200, "columns list",
  );
  assert.equal(tableColumns.total, 3);
  assert.equal(tableColumns.columns[0].key, "plain");
  const tableColumn = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns/columns/tags"),
    200,
    "column get",
  );
  assert.equal(tableColumn.array, true);
  const tableIndex = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns/indexes/by-loc"),
    200,
    "table index get",
  );
  assert.deepEqual(tableIndex.columns, ["loc"]);
  passed("table_shapes");

  // An index does not block the deletion of a column it uses. `Attributes/Delete.php` asks
  // utopia-php/database 10.1.4 `Validator/IndexDependency`, which refuses only an array attribute
  // and only on an adapter with `IndexArrayCast` (MySQL); the reference runs on PostgreSQL.
  // `database-write-semantics-proof.mjs` covers the index pruning the deletion job then does.
  expect(await request("DELETE", "/v1/tablesdb/catalog-tables/tables/all-columns/columns/plain"), 204, "indexed column delete");
  expect(await request("DELETE", "/v1/tablesdb/catalog-tables/tables/all-columns/indexes/by-plain"), 204, "index delete");
  await settleDeleted("catalog-tables", "all-columns", "index", "by-plain");
  await settleDeleted("catalog-tables", "all-columns", "attribute", "plain");
  const goneColumn = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns/columns/plain"),
    404,
    "column gone",
  );
  assert.equal(goneColumn.type, "column_not_found");
  passed("table_indexed_column_delete");

  // Same rule on the legacy route, with a key and a trigram index on the attribute.
  expect(
    await request("DELETE", "/v1/databases/catalog-db/collections/all-types/attributes/plain"),
    204,
    "indexed legacy attribute delete",
  );
  expect(await request("DELETE", "/v1/databases/catalog-db/collections/all-types/indexes/by-plain"), 204, "legacy index delete");
  await settleDeleted("catalog-db", "all-types", "index", "by-plain");
  expect(
    await request("DELETE", "/v1/databases/catalog-db/collections/all-types/indexes/trigram-plain"),
    204,
    "legacy trigram delete",
  );
  await settleDeleted("catalog-db", "all-types", "index", "trigram-plain");
  await settleDeleted("catalog-db", "all-types", "attribute", "plain");
  passed("attribute_indexed_delete");

  // Index validation on the dedicated route reports the reference codes.
  const unknownIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "unknown-index",
      type: "key",
      attributes: ["absent"],
    }),
    400,
    "unknown index attribute",
  );
  assert.equal(unknownIndex.type, "attribute_unknown");
  const unknownColumn = expect(
    await request("POST", "/v1/tablesdb/catalog-tables/tables/all-columns/indexes", {
      key: "unknown-index",
      type: "key",
      columns: ["absent"],
    }),
    400,
    "unknown index column",
  );
  assert.equal(unknownColumn.type, "column_unknown");
  const arrayIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "array-index",
      type: "key",
      attributes: ["tags"],
    }),
    400,
    "array index",
  );
  assert.equal(arrayIndex.type, "index_invalid");
  const fulltextIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "bad-fulltext",
      type: "fulltext",
      attributes: ["count"],
    }),
    400,
    "fulltext index on integer",
  );
  assert.equal(fulltextIndex.type, "index_invalid");
  const trigramIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "bad-trigram",
      type: "trigram",
      attributes: ["body"],
      orders: ["ASC"],
    }),
    400,
    "trigram orders",
  );
  assert.equal(trigramIndex.type, "index_invalid");
  const duplicateIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "unique-state",
      type: "key",
      attributes: ["state"],
    }),
    409,
    "duplicate index",
  );
  assert.equal(duplicateIndex.type, "index_already_exists");
  const invalidDuplicate = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "unique-state",
      type: "fulltext",
      attributes: ["count"],
    }),
    400,
    "invalid definition wins over duplicate key",
  );
  assert.equal(invalidDuplicate.type, "index_invalid");
  const noIndexAttributes = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "no-attributes",
      type: "key",
      attributes: [],
    }),
    400,
    "index without attributes",
  );
  assert.equal(noIndexAttributes.message, "No attributes provided for index");
  const duplicateAttributes = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "duplicate-attributes",
      type: "key",
      attributes: ["state", "state"],
    }),
    400,
    "duplicate index attributes",
  );
  assert.equal(duplicateAttributes.message, "Duplicate attributes provided");
  const missingIndex = expect(
    await request("DELETE", "/v1/databases/catalog-db/collections/all-types/indexes/absent"),
    404,
    "missing index",
  );
  assert.equal(missingIndex.type, "index_not_found");
  const missingAttribute = expect(
    await request("DELETE", "/v1/databases/catalog-db/collections/all-types/attributes/absent"),
    404,
    "missing attribute",
  );
  assert.equal(missingAttribute.type, "attribute_not_found");
  passed("index_validation_codes");

  // Dedicated attribute/index creates return 202 and become available.
  const extraAttribute = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/attributes/varchar", {
      key: "extra",
      size: 24,
      required: false,
    }),
    202,
    "attribute create",
  );
  assert.equal(extraAttribute.key, "extra");
  assert.equal(extraAttribute.status, "processing");
  await settleAvailable("catalog-db", "all-types", "attribute", "extra");
  const availableAttribute = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/attributes/extra"),
    200,
    "attribute available",
  );
  assert.equal(availableAttribute.status, "available");
  assert.equal(availableAttribute.size, 24);
  const revisionAfterAttribute = await revision();
  assert.ok(revisionAfterAttribute > revisionAfterCreate);

  const extraIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "by-extra",
      type: "key",
      attributes: ["extra"],
    }),
    202,
    "index create",
  );
  assert.equal(extraIndex.status, "processing");
  await settleAvailable("catalog-db", "all-types", "index", "by-extra");
  const availableIndex = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/indexes/by-extra"),
    200,
    "index available",
  );
  assert.equal(availableIndex.status, "available");
  const revisionAfterIndex = await revision();
  assert.ok(revisionAfterIndex > revisionAfterAttribute);
  passed("schema_create_202_then_available");

  // The row width follows the schema: `plain` (257) is gone and the
  // varchar(24) `extra` adds 24 * 4 + 1.
  const widthAfterSchemaWrites = allTypesBytes - 257 + 97;
  const afterSchemaWrites = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types"),
    200,
    "collection after schema writes",
  );
  assert.equal(afterSchemaWrites.bytesUsed, widthAfterSchemaWrites);
  passed("row_bytes_follow_schema_writes");

  // A relationship attribute can only be indexed by a spatial/relationship
  // aware definition; the schema endpoints refuse it before writing.
  for (const [tables, databaseId, collectionId] of [
    [false, "catalog-db", "all-types"],
    [true, "catalog-tables", "all-columns"],
  ]) {
    const table = tables ? "all-columns" : "all-types";
    await statement(
      `INSERT INTO platform_collection_schema
         (project_id,database_id,collection_id,kind,key,position,definition,validation)
       VALUES (?,?,?,'attribute','owner',99,?,NULL)`,
      project,
      databaseId,
      collectionId,
      JSON.stringify({
        key: "owner",
        type: "relationship",
        status: "available",
        required: false,
        array: false,
        relatedCollection: table,
        relationType: "oneToOne",
        twoWay: false,
        twoWayKey: "",
        onDelete: "restrict",
        side: "parent",
      }),
    ).run();
  }
  const legacyAlias = expect(
    await request("PATCH", "/v1/databases/catalog-db/collections/all-types/attributes/owner/relationship", {
      description: "relationship through the legacy alias",
    }),
    200,
    "legacy relationship alias",
  );
  assert.equal(legacyAlias.description, "relationship through the legacy alias");
  const legacyAliasRead = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types/attributes/owner"),
    200,
    "legacy relationship alias read",
  );
  assert.equal(legacyAliasRead.description, "relationship through the legacy alias");
  const tableAlias = expect(
    await request("PATCH", "/v1/tablesdb/catalog-tables/tables/all-columns/columns/owner/relationship", {
      description: "relationship through the columns alias",
    }),
    200,
    "columns relationship alias",
  );
  assert.equal(tableAlias.description, "relationship through the columns alias");
  const tableAliasRead = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns/columns/owner"),
    200,
    "columns relationship alias read",
  );
  assert.equal(tableAliasRead.description, "relationship through the columns alias");
  // A relationship column is a VARCHAR(255) key: 255 * 4 + 1 bytes.
  const withRelationship = expect(
    await request("GET", "/v1/databases/catalog-db/collections/all-types"),
    200,
    "collection with relationship",
  );
  assert.equal(withRelationship.bytesUsed, widthAfterSchemaWrites + 1021);
  const tableWithRelationship = expect(
    await request("GET", "/v1/tablesdb/catalog-tables/tables/all-columns"),
    200,
    "table with relationship",
  );
  assert.equal(tableWithRelationship.bytesUsed, 1067 + 32 + 20 + 1021);
  const missingAlias = expect(
    await request("PATCH", "/v1/databases/catalog-db/collections/all-types/attributes/absent/relationship", {
      description: "missing",
    }),
    404,
    "relationship alias missing",
  );
  assert.equal(missingAlias.type, "attribute_not_found");
  passed("relationship_aliases");

  const relationshipAttributeIndex = expect(
    await request("POST", "/v1/databases/catalog-db/collections/all-types/indexes", {
      key: "by-owner",
      type: "key",
      attributes: ["owner"],
    }),
    400,
    "relationship index",
  );
  assert.equal(relationshipAttributeIndex.type, "attribute_type_invalid");
  const relationshipColumnIndex = expect(
    await request("POST", "/v1/tablesdb/catalog-tables/tables/all-columns/indexes", {
      key: "by-owner",
      type: "key",
      columns: ["owner"],
    }),
    400,
    "relationship column index",
  );
  assert.equal(relationshipColumnIndex.type, "column_type_invalid");
  passed("relationship_index_refused");

  // ---------------------------------------------------------------------
  // Cache invalidation, orphan cleanup and identifier reuse.
  // ---------------------------------------------------------------------
  await db.batch([
    statement(
      "INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response) VALUES(?,?,?,?,?)",
      project,
      "catalog-db",
      "all-types",
      "stale-record",
      JSON.stringify({ $id: "stale-record", plain: "stale" }),
    ),
    statement(
      `INSERT INTO platform_record_relations
         (project_id,database_id,parent_collection_id,parent_key,parent_id,
          child_collection_id,child_key,child_id,created_at)
       VALUES(?,?,?,?,?,?,?,?,?)`,
      project,
      "catalog-db",
      "all-types",
      "owner",
      "stale-record",
      "all-types",
      "owner",
      "stale-record",
      "2026-01-01T00:00:00.000+00:00",
    ),
  ]);
  const insertCache = () =>
    db.batch([
      statement(
        `INSERT OR REPLACE INTO platform_list_cache
           (project_id,cache_key,database_id,collection_id,family,kind,privileged,roles,documents,total,expires_at_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?,?)`,
        project,
        "purge-documents",
        "catalog-db",
        "all-types",
        "legacy",
        "documents",
        0,
        "[]",
        JSON.stringify([{ $id: "stale-record" }]),
        null,
        Date.now() + 600000,
      ),
      statement(
        `INSERT OR REPLACE INTO platform_list_cache
           (project_id,cache_key,database_id,collection_id,family,kind,privileged,roles,documents,total,expires_at_ms)
         VALUES(?,?,?,?,?,?,?,?,?,?,?)`,
        project,
        "purge-total",
        "catalog-db",
        "all-types",
        "legacy",
        "total",
        0,
        "[]",
        null,
        1,
        Date.now() + 600000,
      ),
    ]);

  const cacheCount = async (databaseId, collectionId) =>
    (
      await first(
        "SELECT count(*) AS total FROM platform_list_cache WHERE project_id=? AND database_id=? AND collection_id=?",
        project,
        databaseId,
        collectionId,
      )
    ).total;

  await insertCache();
  assert.equal(await cacheCount("catalog-db", "all-types"), 2);
  expect(
    await request("PUT", "/v1/databases/catalog-db/collections/all-types", { purge: true }),
    200,
    "collection purge",
  );
  assert.equal(await cacheCount("catalog-db", "all-types"), 0);
  assert.equal(
    (await first("SELECT count(*) AS total FROM platform_record_relations WHERE project_id=? AND database_id='catalog-db'", project))
      .total,
    1,
  );
  await insertCache();
  expect(
    await request("PUT", "/v1/databases/catalog-db/collections/all-types", { purge: false }),
    200,
    "collection keep cache",
  );
  assert.equal(await cacheCount("catalog-db", "all-types"), 2);
  passed("collection_purge");

  expect(await request("DELETE", "/v1/databases/catalog-db"), 204, "database delete");
  const deletedDatabase = await first(
    "SELECT id FROM platform_database_catalog WHERE project_id=? AND id='catalog-db'",
    project,
  );
  assert.equal(deletedDatabase, null);
  assert.equal(await cacheCount("catalog-db", "all-types"), 0);
  for (const [table, column] of [
    ["platform_collection_catalog", "id"],
    ["platform_collection_schema", "collection_id"],
    ["platform_data_records", "id"],
    ["platform_record_relations", "parent_id"],
    ["platform_record_sequences", "collection_id"],
    ["platform_schema_jobs", "collection_id"],
  ]) {
    const row = await first(
      `SELECT count(*) AS total FROM ${table} WHERE project_id=? AND database_id='catalog-db'`,
      project,
    );
    assert.equal(row.total, 0, `${table} kept rows for the deleted database (${column})`);
  }
  const otherStillThere = await first(
    "SELECT id FROM platform_database_catalog WHERE project_id=? AND id='catalog-db'",
    other,
  );
  assert.equal(otherStillThere.id, "catalog-db");
  passed("database_delete_cleanup_and_isolation");

  const restored = expect(
    await request("POST", "/v1/databases", { databaseId: "catalog-db", name: "Restored" }),
    201,
    "database recreate",
  );
  assert.equal(restored.name, "Restored");
  const restoredCollection = expect(
    await request("POST", "/v1/databases/catalog-db/collections", { collectionId: "all-types", name: "Restored" }),
    201,
    "collection recreate",
  );
  assert.equal(restoredCollection.$id, "all-types");
  assert.equal(
    (await first("SELECT count(*) AS total FROM platform_data_records WHERE project_id=? AND database_id='catalog-db'", project))
      .total,
    0,
  );
  passed("catalog_identifier_reuse_without_stale_state");

  const deleteEvent = await first(
    `SELECT count(*) AS total FROM platform_outbox
     WHERE project_id=? AND audit_event='database.delete' AND audit_resource='database/catalog-db'`,
    project,
  );
  assert.ok(deleteEvent.total >= 1);
  passed("database_delete_event");

  // ---------------------------------------------------------------------
  // VectorsDB enabled/dimension semantics.
  // ---------------------------------------------------------------------
  expect(await request("POST", "/v1/vectorsdb", { databaseId: "catalog-vectors", name: "Vectors" }), 201, "vectors database");
  let vector = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections", {
      collectionId: "vector-items",
      name: "Vector items",
      dimension: 5,
      enabled: false,
    }),
    201,
    "vector collection",
  );
  assert.equal(vector.dimension, 5);
  assert.equal(vector.enabled, false);
  // Reference VectorsDB Create answers `dynamic($collection)` with the row
  // `createDocument()` returned before the default attributes and index were
  // written, and never calls `addRowBytesInfo()`.
  assert.deepEqual(vector.attributes, []);
  assert.deepEqual(vector.indexes, []);
  assert.equal(vector.bytesMax, 0);
  assert.equal(vector.bytesUsed, 0);
  passed("vectors_create_answers_metadata_row");

  vector = expect(await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items"), 200, "vector get");
  assert.deepEqual(vector.attributes.map((item) => item.key), ["embeddings", "metadata"]);
  assert.equal(vector.attributes[0].size, 5);
  assert.equal(vector.attributes[1].type, "object");
  assert.equal(vector.indexes[0].key, "_key_metadata");
  assert.equal(vector.indexes[0].type, "object");
  // vector(5) is 5 * 4 bytes and the object attribute a 20-byte pointer.
  assert.equal(vector.bytesMax, 65535);
  assert.equal(vector.bytesUsed, 1067 + 20 + 20);
  passed("vectors_create_defaults");

  // `name` has no optional flag on the VectorsDB update route.
  const vectorWithoutName = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", { dimension: 7, enabled: null }),
    400,
    "vector update without name",
  );
  assert.equal(vectorWithoutName.type, "general_argument_invalid");
  assert.equal(vectorWithoutName.message, 'Param "name" is not optional.');
  const vectorNullName = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", { name: null, dimension: 7 }),
    400,
    "vector update with a null name",
  );
  assert.equal(
    vectorNullName.message,
    "Invalid `name` param: Value must be a valid string and no longer than 128 chars",
  );
  assert.equal(
    (await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items")).body.dimension,
    5,
    "a refused update leaves the dimension unchanged",
  );
  passed("vectors_update_requires_name");

  vector = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", {
      name: "Vector items",
      dimension: 7,
      enabled: null,
    }),
    200,
    "vector dimension update",
  );
  assert.equal(vector.dimension, 7);
  assert.equal(vector.enabled, false);
  assert.equal(vector.attributes[0].size, 5);
  // VectorsDB Update renders `$updated` without `addRowBytesInfo()` either.
  assert.equal(vector.bytesMax, 0);
  assert.equal(vector.bytesUsed, 0);
  vector = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", { name: "Renamed vector" }),
    200,
    "vector omit enabled",
  );
  assert.equal(vector.enabled, false);
  assert.equal(vector.name, "Renamed vector");
  vector = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", {
      name: "Renamed vector",
      enabled: true,
    }),
    200,
    "vector enable",
  );
  assert.equal(vector.enabled, true);
  vector = expect(
    await request("PUT", "/v1/vectorsdb/catalog-vectors/collections/vector-items", {
      name: "Renamed vector",
      enabled: null,
    }),
    200,
    "vector null enabled",
  );
  assert.equal(vector.enabled, true);
  const badDimension = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections", {
      collectionId: "bad-vector",
      name: "Bad",
      dimension: 0,
    }),
    400,
    "vector dimension invalid",
  );
  assert.equal(badDimension.type, "general_argument_invalid");
  assert.equal(badDimension.message, "Invalid `dimension` param: Value must be a valid range between 1 and 16,000");
  const missingDimension = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections", { collectionId: "bad-vector", name: "Bad" }),
    400,
    "vector dimension missing",
  );
  assert.equal(missingDimension.message, 'Param "dimension" is not optional.');
  const nullDimension = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections", {
      collectionId: "bad-vector",
      name: "Bad",
      dimension: null,
    }),
    400,
    "vector dimension null",
  );
  assert.equal(nullDimension.message, "Invalid `dimension` param: Value must be a valid range between 1 and 16,000");
  assert.equal(
    await first("SELECT id FROM platform_collection_catalog WHERE project_id=? AND id='bad-vector'", project),
    null,
  );
  passed("vectors_update_enabled_dimension");

  const vectorList = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections"), 200, "vector list",
  );
  assert.equal(vectorList.total, 1);
  assert.equal(vectorList.collections[0].dimension, 7);
  // The listed dimension moved, the stored vector attribute did not: the width
  // still counts vector(5).
  assert.equal(vectorList.collections[0].bytesMax, 65535);
  assert.equal(vectorList.collections[0].bytesUsed, 1067 + 20 + 20);
  const vectorIndexes = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes"), 200, "vector indexes",
  );
  assert.equal(vectorIndexes.total, 1);
  assert.equal(vectorIndexes.indexes[0].key, "_key_metadata");
  assert.equal(vectorIndexes.indexes[0].type, "object");
  const vectorIndex = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes/_key_metadata"),
    200,
    "vector index get",
  );
  assert.deepEqual(vectorIndex.attributes, ["metadata"]);
  const legacyList = expect(await request("GET", "/v1/databases"), 200, "legacy list after vectors");
  assert.ok(!legacyList.databases.some((item) => item.$id === "catalog-vectors"));
  passed("vectors_list_shape");

  // VectorsDB index writes: HNSW on the vector attribute and object on the
  // metadata attribute, both through the previously missing routes.
  const vectorIndexCreate = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "by-embeddings",
      type: "hnsw_euclidean",
      attributes: ["embeddings"],
    }),
    202,
    "vector hnsw index create",
  );
  assert.equal(vectorIndexCreate.key, "by-embeddings");
  assert.equal(vectorIndexCreate.type, "hnsw_euclidean");
  assert.equal(vectorIndexCreate.status, "processing");
  await settleAvailable("catalog-vectors", "vector-items", "index", "by-embeddings");
  const vectorHnsw = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes/by-embeddings"),
    200,
    "vector hnsw index get",
  );
  assert.equal(vectorHnsw.status, "available");
  assert.deepEqual(vectorHnsw.attributes, ["embeddings"]);
  const vectorObjectCreate = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "by-metadata",
      type: "object",
      attributes: ["metadata"],
    }),
    202,
    "vector object index create",
  );
  assert.equal(vectorObjectCreate.type, "object");
  await settleAvailable("catalog-vectors", "vector-items", "index", "by-metadata");
  const vectorIndexesAfter = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes"),
    200,
    "vector indexes after",
  );
  assert.equal(vectorIndexesAfter.total, 3);
  const vectorIndexDuplicate = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "_key_metadata",
      type: "object",
      attributes: ["metadata"],
    }),
    409,
    "vector index duplicate",
  );
  assert.equal(vectorIndexDuplicate.type, "index_already_exists");
  const vectorFulltext = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "bad-fulltext",
      type: "fulltext",
      attributes: ["embeddings"],
    }),
    400,
    "vector fulltext refused",
  );
  assert.equal(vectorFulltext.type, "general_argument_invalid");
  const vectorWrongAttribute = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "bad-hnsw",
      type: "hnsw_euclidean",
      attributes: ["metadata"],
    }),
    400,
    "vector hnsw on object",
  );
  assert.equal(vectorWrongAttribute.type, "index_invalid");
  const vectorUnknown = expect(
    await request("POST", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes", {
      key: "bad-unknown",
      type: "key",
      attributes: ["absent"],
    }),
    400,
    "vector unknown attribute",
  );
  assert.equal(vectorUnknown.type, "attribute_unknown");
  const vectorIndexDenied = expect(
    await request(
      "POST",
      "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes",
      { key: "denied", type: "key", attributes: ["metadata"] },
      { key: vectorKey },
    ),
    401,
    "vector index scope",
  );
  assert.equal(vectorIndexDenied.type, "general_unauthorized_scope");
  expect(
    await request("DELETE", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes/by-embeddings"),
    204,
    "vector hnsw delete",
  );
  await settleDeleted("catalog-vectors", "vector-items", "index", "by-embeddings");
  const vectorDeleted = expect(
    await request("GET", "/v1/vectorsdb/catalog-vectors/collections/vector-items/indexes/by-embeddings"),
    404,
    "vector index deleted",
  );
  assert.equal(vectorDeleted.type, "index_not_found");
  passed("vectors_index_writes");

  expect(await request("POST", "/v1/documentsdb", { databaseId: "catalog-documents", name: "Documents" }), 201, "documents database");
  const documentCollection = expect(
    await request("POST", "/v1/documentsdb/catalog-documents/collections", {
      collectionId: "document-items",
      name: "Document items",
      indexes: [{ key: "by-name", type: "key", attributes: ["name"] }],
    }),
    201,
    "documents collection",
  );
  assert.deepEqual(documentCollection.attributes, []);
  assert.deepEqual(documentCollection.indexes[0].attributes, ["name"]);
  // DocumentsDB Create is the legacy action: one cast length per index
  // attribute and the project adapter's row bytes over no attribute.
  assert.deepEqual(documentCollection.indexes[0].lengths, [0]);
  assert.equal(documentCollection.bytesMax, 65535);
  assert.equal(documentCollection.bytesUsed, 1067);
  const documentRead = expect(
    await request("GET", "/v1/documentsdb/catalog-documents/collections/document-items"),
    200,
    "documents collection get",
  );
  assert.equal(documentRead.bytesMax, 65535);
  assert.equal(documentRead.bytesUsed, 1067);
  assert.deepEqual(documentRead.indexes[0].lengths, [0]);
  const documentIndexes = expect(
    await request("GET", "/v1/documentsdb/catalog-documents/collections/document-items/indexes"),
    200,
    "documents indexes",
  );
  assert.equal(documentIndexes.total, 1);
  assert.equal(documentIndexes.indexes[0].key, "by-name");
  const documentIndex = expect(
    await request("GET", "/v1/documentsdb/catalog-documents/collections/document-items/indexes/by-name"),
    200,
    "documents index get",
  );
  assert.deepEqual(documentIndex.attributes, ["name"]);
  const documentIndexCreate = expect(
    await request("POST", "/v1/documentsdb/catalog-documents/collections/document-items/indexes", {
      key: "by-state",
      type: "key",
      attributes: ["state"],
    }),
    202,
    "documents index create",
  );
  assert.equal(documentIndexCreate.key, "by-state");
  assert.equal(documentIndexCreate.status, "processing");
  await settleAvailable("catalog-documents", "document-items", "index", "by-state");
  const documentIndexAvailable = expect(
    await request("GET", "/v1/documentsdb/catalog-documents/collections/document-items/indexes/by-state"),
    200,
    "documents index available",
  );
  assert.equal(documentIndexAvailable.status, "available");
  assert.deepEqual(documentIndexAvailable.attributes, ["state"]);
  const documentIndexDuplicate = expect(
    await request("POST", "/v1/documentsdb/catalog-documents/collections/document-items/indexes", {
      key: "by-state",
      type: "key",
      attributes: ["state"],
    }),
    409,
    "documents index duplicate",
  );
  assert.equal(documentIndexDuplicate.type, "index_already_exists");
  const documentFulltext = expect(
    await request("POST", "/v1/documentsdb/catalog-documents/collections/document-items/indexes", {
      key: "search-name",
      type: "fulltext",
      attributes: ["name"],
    }),
    202,
    "documents fulltext index create",
  );
  assert.equal(documentFulltext.type, "fulltext");
  await settleAvailable("catalog-documents", "document-items", "index", "search-name");
  expect(
    await request("DELETE", "/v1/documentsdb/catalog-documents/collections/document-items/indexes/by-state"),
    204,
    "documents index delete",
  );
  await settleDeleted("catalog-documents", "document-items", "index", "by-state");
  const documentIndexDeleted = expect(
    await request("GET", "/v1/documentsdb/catalog-documents/collections/document-items/indexes/by-state"),
    404,
    "documents index deleted",
  );
  assert.equal(documentIndexDeleted.type, "index_not_found");
  passed("documents_index_writes");

  const documentsWithAttributes = expect(
    await request("POST", "/v1/documentsdb/catalog-documents/collections", {
      collectionId: "unsupported-attributes",
      name: "Unsupported",
      attributes: [{ key: "name", type: "string", size: 10 }],
    }),
    400,
    "documents attributes refused",
  );
  assert.equal(documentsWithAttributes.type, "general_argument_invalid");
  passed("documents_list_shape_attributes_refused");

  // `name` has no optional flag on the DocumentsDB update route either.
  const documentWithoutName = expect(
    await request("PUT", "/v1/documentsdb/catalog-documents/collections/document-items", {
      description: "no name",
      documentSecurity: true,
    }),
    400,
    "documents update without name",
  );
  assert.equal(documentWithoutName.message, 'Param "name" is not optional.');
  const documentUpdated = expect(
    await request("PUT", "/v1/documentsdb/catalog-documents/collections/document-items", {
      name: "Document items",
      description: "named",
      documentSecurity: true,
    }),
    200,
    "documents update",
  );
  assert.equal(documentUpdated.description, "named");
  assert.equal(documentUpdated.bytesMax, 65535);
  assert.equal(documentUpdated.bytesUsed, 1067);
  const legacyWithoutName = expect(
    await request("PUT", "/v1/tablesdb/catalog-tables/tables/all-columns", { rowSecurity: false }),
    200,
    "tables update without name",
  );
  assert.equal(legacyWithoutName.name, "All columns");
  passed("documents_update_requires_name");

  // Every Delete event payload is the collection without `addRowBytesInfo()`.
  expect(
    await request("DELETE", "/v1/documentsdb/catalog-documents/collections/document-items"),
    204,
    "documents collection delete",
  );
  const deletedPayload = JSON.parse(
    (
      await first(
        `SELECT payload FROM platform_outbox
         WHERE project_id=? AND audit_event='collection.delete'
           AND audit_resource='database/catalog-documents/collection/document-items'`,
        project,
      )
    ).payload,
  );
  assert.equal(deletedPayload.$id, "document-items");
  assert.equal(deletedPayload.bytesMax, 0);
  assert.equal(deletedPayload.bytesUsed, 0);
  passed("collection_delete_event_without_row_bytes");

  process.stdout.write(
    JSON.stringify({ suite: "catalog-schema-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}