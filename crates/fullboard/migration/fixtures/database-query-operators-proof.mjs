// Proof for the record `search`, `notSearch` and spatial query operators.
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-query-operators-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>
//
// Apply the D1 migrations of the frozen bundle to the persistence directory
// first (for example `wrangler d1 migrations apply PLATFORM --local
// --persist-to <state>`), then run this file from the repository root. The
// proof creates its project, database, collections, attributes, indexes and
// records through the public HTTP API, so it exercises the write paths that
// keep `platform_record_search` in sync as well as the read path.
//
// Covered:
//   * search over a declared fulltext index: token OR, prefix on the last
//     token, exact phrase, case folding, attribute scope (a word present only
//     in another indexed attribute does not match);
//   * notSearch;
//   * pagination across search pages with `cursorAfter` and with offset;
//   * a search on a collection without a fulltext index answers 400;
//   * point distance in coordinate units and in metres;
//   * intersects, touches, overlaps, crosses, covers and spatialEquals, with
//     a spatial predicate combined with a page cut;
//   * invalid geometry and invalid distance values answer 400.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-query-operators-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-query-operators";
const key = "standard_synthetic_parity_query_operators";
const scopes = [
  "databases.read",
  "databases.write",
  "collections.read",
  "collections.write",
  "documents.read",
  "documents.write",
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
    queueProducers: { EVENTS: "query-operators-events" },
    queueConsumers: { "query-operators-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-query-operators-key" },
  }),
);

let database;
let articles;
let notes;

async function request(method, path, { json, query, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  let target = "http://127.0.0.1/v1" + path;
  if (query?.length) {
    const params = new URLSearchParams();
    for (const entry of query) {
      params.append("queries[]", typeof entry === "string" ? entry : JSON.stringify(entry));
    }
    target += "?" + params.toString();
  }
  const response = await runtime.dispatchFetch(target, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

function query(method, attribute, values) {
  return JSON.stringify({ method, attribute, values });
}

const ids = (body) => (body[Object.keys(body).find((name) => Array.isArray(body[name]))] ?? []).map((row) => row.$id);
const list = (queries, status = 200) =>
  request("GET", `/databases/${database}/collections/${articles}/documents`, { query: queries, status });

async function waitFor(path) {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const model = await request("GET", path);
    if (model.status === "available") {
      return model;
    }
    if (model.status === "failed") {
      throw new Error(`${path} failed: ${model.error}`);
    }
    await wait(100);
  }
  throw new Error(`${path} did not become available`);
}

async function collection(collectionId, attributes, indexes) {
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: {
      collectionId,
      name: collectionId,
      documentSecurity: true,
      permissions: [],
    },
  });
  for (const [type, definition] of attributes) {
    await request("POST", `/databases/${database}/collections/${collectionId}/attributes/${type}`, {
      status: 202,
      json: definition,
    });
    await waitFor(`/databases/${database}/collections/${collectionId}/attributes/${definition.key}`);
  }
  for (const index of indexes) {
    await request("POST", `/databases/${database}/collections/${collectionId}/indexes`, {
      status: 202,
      json: index,
    });
    await waitFor(`/databases/${database}/collections/${collectionId}/indexes/${index.key}`);
  }
}

async function record(collectionId, id, data) {
  await request("POST", `/databases/${database}/collections/${collectionId}/documents`, {
    status: 201,
    json: { documentId: id, data },
  });
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest, JSON.stringify(scopes)),
  ]);

  database = "query-operators-db";
  articles = "articles";
  notes = "notes";

  await request("DELETE", `/databases/${database}`, { status: 404 }).catch(() => undefined);
  await request("POST", "/databases", {
    status: 201,
    json: { databaseId: database, name: "Query operators proof" },
  });

  await collection(
    articles,
    [
      ["string", { key: "title", size: 256, required: false }],
      ["string", { key: "body", size: 512, required: false }],
      ["point", { key: "location", required: false }],
      ["line", { key: "route", required: false }],
      ["polygon", { key: "area", required: false }],
    ],
    [
      { key: "fts_title", type: "fulltext", attributes: ["title"] },
      { key: "fts_body", type: "fulltext", attributes: ["body"] },
      { key: "by_location", type: "spatial", attributes: ["location"] },
      { key: "by_area", type: "spatial", attributes: ["area"] },
    ],
  );
  await collection(notes, [["string", { key: "text", size: 256, required: false }]], []);

  await record(articles, "article-1", {
    title: "Captain America",
    body: "A hero with a shield",
    location: [6, 6],
    route: [[1, 1], [2, 2]],
    area: [[[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]],
  });
  await record(articles, "article-2", {
    title: "Spider-Man: Homecoming",
    body: "A young hero returns",
    location: [7, 6],
    route: [[10, 10], [20, 20]],
    area: [[[20, 20], [30, 20], [30, 30], [20, 30], [20, 20]]],
  });
  await record(articles, "article-3", {
    title: "Romance Novel",
    body: "A love story in Paris",
    location: [25, 25],
    route: [[25, 25], [35, 35]],
    area: [[[40, 40], [50, 40], [50, 50], [40, 50], [40, 40]]],
  });
  await record(articles, "article-4", {
    title: "Captain Marvel",
    body: "A cosmic hero",
    location: [6.5, 6],
    route: [[5, 5], [6, 6]],
    area: [[[2, 2], [4, 2], [4, 4], [2, 4], [2, 2]]],
  });
  // Three titles share the token "hero" so the search spans more than one
  // page; their bodies contain another token to keep notSearch meaningful.
  await record(articles, "hero-1", { title: "Hero One", body: "first chronicle" });
  await record(articles, "hero-2", { title: "Hero Two", body: "second chronicle" });
  await record(articles, "hero-3", { title: "Hero Three", body: "third chronicle" });
  await record(notes, "note-1", { text: "Captain America is a hero" });

  // Search: token OR on the last-token prefix, exact phrase, case folding.
  let page = await list([query("search", "title", ["captain america"])]);
  assert.deepEqual(ids(page), ["article-1", "article-4"], "token OR with a prefix on the last token");
  assert.equal(page.total, 2, "search total is computed before the page");

  page = await list([query("search", "title", ['"Captain America"'])]);
  assert.deepEqual(ids(page), ["article-1"], "exact phrase");
  assert.equal(page.total, 1);

  page = await list([query("search", "title", ["SPID"])]);
  assert.deepEqual(ids(page), ["article-2"], "case folding and prefix match");

  // Attribute scope: "shield" lives only in `body`, which has its own index.
  page = await list([query("search", "title", ["shield"])]);
  assert.deepEqual(ids(page), [], "a term in another indexed attribute does not match title");
  page = await list([query("search", "body", ["shield"])]);
  assert.deepEqual(ids(page), ["article-1"], "the same term matches its own attribute");

  // notSearch.
  page = await list([query("notSearch", "body", ["hero"])]);
  assert.deepEqual(ids(page), ["article-3", "hero-1", "hero-2", "hero-3"]);

  // Pagination across search pages: default order is sequence ascending.
  page = await list([query("search", "title", ["hero"]), query("limit", "", [2])]);
  assert.deepEqual(ids(page), ["hero-1", "hero-2"]);
  assert.equal(page.total, 3);
  page = await list([
    query("search", "title", ["hero"]),
    query("limit", "", [2]),
    query("cursorAfter", "", ["hero-2"]),
  ]);
  assert.deepEqual(ids(page), ["hero-3"], "cursorAfter continues the search page");
  page = await list([query("search", "title", ["hero"]), query("limit", "", [2]), query("offset", "", [2])]);
  assert.deepEqual(ids(page), ["hero-3"], "offset continues the search page");

  // No fulltext index on `notes.text`.
  const missing = await request(
    "GET",
    `/databases/${database}/collections/${notes}/documents`,
    { query: [query("search", "text", ["captain"])], status: 400 },
  );
  assert.equal(missing.type, "general_query_invalid", "missing fulltext index is a 400 query error");

  // Point distance, coordinate units.
  page = await list([query("distanceLessThan", "location", [[[6, 6], 0.6, false]])]);
  assert.deepEqual(ids(page), ["article-1", "article-4"], "planar radius keeps both nearby points");
  page = await list([query("distanceEqual", "location", [[[6, 6], 0, false]])]);
  assert.deepEqual(ids(page), ["article-1"], "distance 0 is the exact point");
  page = await list([query("distanceNotEqual", "location", [[[7, 6], 1, false]])]);
  assert.deepEqual(
    ids(page),
    ["article-2", "article-3", "article-4"],
    "records without the attribute are not a distance match",
  );
  page = await list([query("distanceGreaterThan", "location", [[[6, 6], 5, false]])]);
  assert.deepEqual(ids(page), ["article-3"], "far point outside the planar radius");

  // Point distance, metres.
  await record(articles, "metre-0", { title: "Metre zero", location: [0, 0] });
  await record(articles, "metre-1", { title: "Metre one", location: [0.009, 0] });
  page = await list([query("distanceLessThan", "location", [[[0, 0], 1500, true]])]);
  assert.ok(ids(page).includes("metre-0") && ids(page).includes("metre-1"), "1500 m covers both metre points");
  page = await list([query("distanceLessThan", "location", [[[0, 0], 500, true]])]);
  assert.deepEqual(ids(page), ["metre-0"], "500 m keeps only the exact point");
  page = await list([query("distanceGreaterThan", "location", [[[0, 0], 500, true]])]);
  assert.ok(ids(page).includes("metre-1"), "500 m excludes the exact point");

  // Geometry predicates.
  page = await list([query("intersects", "area", [[5, 5]])]);
  assert.deepEqual(ids(page), ["article-1"], "point intersects the first polygon");
  page = await list([query("notIntersects", "area", [[60, 60]])]);
  assert.deepEqual(ids(page), ["article-1", "article-2", "article-3", "article-4"], "notIntersects keeps every stored polygon");
  page = await list([query("touches", "area", [[[[10, 10], [20, 10], [20, 20], [10, 20], [10, 10]]]])]);
  assert.deepEqual(ids(page), ["article-1", "article-2"], "corner contact touches both polygons");
  page = await list([query("overlaps", "area", [[[[5, 5], [12, 5], [12, 12], [5, 12], [5, 5]]]])]);
  assert.deepEqual(ids(page), ["article-1"], "shared area overlaps the first polygon");
  page = await list([query("crosses", "route", [[[1, 2], [2, 1]]])]);
  assert.deepEqual(ids(page), ["article-1"], "the query line crosses the first route");
  page = await list([query("covers", "area", [[2, 2]])]);
  assert.deepEqual(ids(page), ["article-1", "article-4"], "both polygons cover (2,2)");
  page = await list([query("spatialEquals", "area", [[[[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]]])]);
  assert.deepEqual(ids(page), ["article-1"], "spatialEquals matches the same polygon");
  page = await list([query("contains", "area", [[5, 5]])]);
  assert.deepEqual(ids(page), ["article-1"], "contains maps to covers");
  page = await list([query("equal", "area", [[[[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]]])]);
  assert.deepEqual(ids(page), ["article-1"], "equal maps to spatialEquals");

  // A spatial filter before the page cut: four points are within 5 degrees,
  // two pages of two rows must not drop or repeat a row.
  page = await list([query("distanceLessThan", "location", [[[6, 6], 20, false]]), query("limit", "", [2])]);
  assert.deepEqual(ids(page), ["article-1", "article-2"], "first spatial page");
  page = await list([
    query("distanceLessThan", "location", [[[6, 6], 20, false]]),
    query("limit", "", [2]),
    query("offset", "", [2]),
  ]);
  assert.deepEqual(ids(page), ["article-4", "metre-0"], "second spatial page after the cut");

  // Invalid geometry and invalid distance values are 400.
  const badGeometry = await list([query("intersects", "area", [[200, 0]])], 400);
  assert.equal(badGeometry.type, "general_query_invalid");
  const badDistance = await list([query("distanceLessThan", "location", [[[6, 6, 6], 1, false]])], 400);
  assert.equal(badDistance.type, "general_query_invalid");

  // The search index follows record updates and deletes.
  await request("PATCH", `/databases/${database}/collections/${articles}/documents/article-1`, {
    json: { data: { title: "Captain America Updated" } },
  });
  page = await list([query("search", "title", ["updated"])]);
  assert.deepEqual(ids(page), ["article-1"], "an update is searchable immediately");
  await request("DELETE", `/databases/${database}/collections/${articles}/documents/article-1`, { status: 204 });
  page = await list([query("search", "title", ["updated"])]);
  assert.deepEqual(ids(page), [], "a deleted record leaves the search index");

  console.log("database-query-operators-proof: all checks passed");
} finally {
  await runtime.dispose();
}