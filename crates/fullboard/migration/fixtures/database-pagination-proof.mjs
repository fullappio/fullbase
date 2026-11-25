// Pagination proof: Document-form cursors, the reference 400 for a missing
// cursor, `$sequence` tie-breaking, and catalog `search`.
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-pagination-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node database-pagination-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-pagination";
const key = "standard_synthetic_parity_pagination";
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
    queueProducers: { EVENTS: "pagination-events" },
    queueConsumers: { "pagination-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-pagination-key" },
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
      params.append("queries[]", typeof entry === "string" ? entry : JSON.stringify(entry));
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

const query = (method, attribute, values) => JSON.stringify({ method, attribute, values });
const ids = (body) => body.documents.map((row) => row.$id);

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest, JSON.stringify(["databases.read", "databases.write", "collections.read", "collections.write", "documents.read", "documents.write"])),
  ]);

  const database = "pagination-db";
  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: "Pagination Alpha" } });
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: { collectionId: "items", name: "Pagination Items", documentSecurity: true, permissions: [] },
  });
  await request("POST", `/databases/${database}/collections/items/attributes/string`, {
    status: 202,
    json: { key: "name", size: 64, required: false },
  });
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const attribute = await request("GET", `/databases/${database}/collections/items/attributes/name`);
    if (attribute.status === "available") break;
    if (attribute.status === "failed") throw new Error(`attribute failed: ${attribute.error}`);
    await wait(100);
  }

  // IDs sort opposite to creation order so the old `$id` tie-break would pick
  // a different first row for equal names.
  for (const [documentId, name] of [
    ["z1", "alpha"],
    ["a1", "alpha"],
    ["z2", "beta"],
    ["a2", "beta"],
    ["m1", "gamma"],
  ]) {
    await request("POST", `/databases/${database}/collections/items/documents`, {
      status: 201,
      json: { documentId, data: { name } },
    });
  }

  const base = `${"/databases/" + database + "/collections/items/documents"}`;
  let page = await request("GET", base, {
    query: [query("orderAsc", "name", []), query("limit", "", [2])],
  });
  assert.deepEqual(ids(page), ["z1", "a1"], "equal names break ties on $sequence, not $id");

  page = await request("GET", base, {
    query: [
      query("orderAsc", "name", []),
      query("limit", "", [2]),
      query("cursorAfter", "", [{ $id: "a1" }]),
    ],
  });
  assert.deepEqual(ids(page), ["z2", "a2"], "the Document cursor form continues the page");

  page = await request("GET", base, {
    query: [
      query("orderAsc", "name", []),
      query("limit", "", [2]),
      query("cursorBefore", "", [{ $id: "z2" }]),
    ],
  });
  assert.deepEqual(ids(page), ["z1", "a1"], "the Document cursor form also works backwards");

  const missing = await request("GET", base, {
    status: 400,
    query: [query("orderAsc", "name", []), query("cursorAfter", "", [{ $id: "does-not-exist" }])],
  });
  assert.equal(missing.type, "general_cursor_not_found", "a missing cursor is the reference 400");

  // Catalog search: databases and collections.
  await request("POST", "/databases", { status: 201, json: { databaseId: "other-db", name: "Unrelated Store" } });
  let databases = await request("GET", "/databases?search=pagination");
  assert.deepEqual(databases.databases.map((row) => row.$id), [database]);
  databases = await request("GET", "/databases?search=store");
  assert.deepEqual(databases.databases.map((row) => row.$id), ["other-db"]);

  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: { collectionId: "notes", name: "Pagination Notes", documentSecurity: true, permissions: [] },
  });
  const collections = await request("GET", `/databases/${database}/collections?search=notes`);
  assert.deepEqual(collections.collections.map((row) => row.$id), ["notes"]);

  console.log("database-pagination-proof: all checks passed");
} finally {
  await runtime.dispose();
}