// Usage: node crates/fullboard/migration/fixtures/reviews-engine-proof.mjs <worker bundle directory> <local D1 persistence directory>
//
// Applies nothing: apply the D1 migrations into the persistence directory first, then this proof
// seeds two projects with schema catalogs and drives the real Worker over Miniflare.
//
//   crates/fullboard/worker/src/reviews.rs
//   crates/fullboard/worker/src/reviews/{engine,query,repository,review,report}.rs
//   crates/fullboard/worker/migrations/0109_reviews.sql
//
// It covers the local deterministic analysis engine through both surfaces:
//   - POST /v1/reviews creates a completed review, its lifecycle events and its findings;
//   - POST /v1/reports creates a databaseAnalyzer report with Advisor insights and index CTAs;
//   - review update/delete, report/insight reads and insight status transitions;
//   - deterministic finding shapes across two runs, project isolation and scopes;
//   - the explicit 501s that still need a third party (repository tokens, Lighthouse/audit).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node reviews-engine-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const reviewSecret = "synthetic-reviews-engine-secret";
const projectA = "reviews-engine-a";
const projectB = "reviews-engine-b";
const keyA = "standard_reviews_engine_a";
const keyB = "standard_reviews_engine_b";
const readOnlyKey = "standard_reviews_engine_read";
const reportsWriterKey = "standard_reviews_engine_reports";
const insightsWriterKey = "standard_reviews_engine_insights";
const reviewsWriterKey = "standard_reviews_engine_reviews";
const fullScopes = ["reviews.read", "reviews.write", "reports.read", "reports.write", "insights.read", "insights.write"];
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "reviews-engine-proof:" + scenario, status: "passed" });
const stamp = () => new Date().toISOString();

const expectedFindings = [
  {
    severity: "critical",
    path: "databases/main/collections/orders",
    line: 1,
    endLine: 1,
    category: "security",
    title: "Collection `orders` is publicly readable",
  },
  {
    severity: "critical",
    path: "databases/main/collections/orders",
    line: 1,
    endLine: 1,
    category: "security",
    title: "Collection `orders` is publicly writable",
  },
  {
    severity: "critical",
    path: "databases/main/collections/orders/attributes/apiSecret",
    line: 3,
    endLine: 3,
    category: "security",
    title: "Attribute `apiSecret` looks sensitive but is not encrypted",
  },
  {
    severity: "critical",
    path: "databases/tables/tables/profiles/attributes/token",
    line: 2,
    endLine: 2,
    category: "security",
    title: "Column `token` looks sensitive but is not encrypted",
  },
  {
    severity: "major",
    path: "databases/main/collections/auditLogs",
    line: 1,
    endLine: 1,
    category: "performance",
    title: "Collection `auditLogs` has rows but no index",
  },
  {
    severity: "major",
    path: "databases/main/collections/orders",
    line: 1,
    endLine: 1,
    category: "security",
    title: "Collection `orders` is writable by every signed-in user",
  },
  {
    severity: "minor",
    path: "databases/main/collections/auditLogs",
    line: 1,
    endLine: 1,
    category: "security",
    title: "Collection `auditLogs` is readable by every signed-in user",
  },
  {
    severity: "minor",
    path: "databases/main/collections/orders/attributes/notes",
    line: 4,
    endLine: 4,
    category: "schema",
    title: "Attribute `notes` accepts unbounded values",
  },
  {
    severity: "minor",
    path: "databases/tables/tables/profiles/attributes/owner",
    line: 1,
    endLine: 1,
    category: "performance",
    title: "Relationship Column `owner` is not indexed",
  },
  {
    severity: "info",
    path: "databases/main/collections/orders/attributes/customerEmail",
    line: 2,
    endLine: 2,
    category: "performance",
    title: "Email Attribute `customerEmail` is not indexed",
  },
];

function options() {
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
    queueProducers: { EVENTS: "reviews-engine-proof-events" },
    queueConsumers: { "reviews-engine-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-reviews-engine-key",
      _APP_REVIEWS_SECRET: reviewSecret,
    },
  });
}

async function request(method, path, { project, key, secret, json, query, status = 200, raw = false } = {}) {
  const headers = {};
  if (project) headers["x-appwrite-project"] = project;
  if (key) headers["x-appwrite-key"] = key;
  if (secret) headers["x-appwrite-reviews-secret"] = secret;
  if (json !== undefined) headers["content-type"] = "application/json";
  let target = "http://127.0.0.1/v1" + path;
  if (query) {
    const parts = [];
    for (const [name, value] of Object.entries(query)) {
      if (name === "queries") {
        value.forEach((entry, index) => parts.push(`queries[${index}]=${encodeURIComponent(entry)}`));
      } else {
        parts.push(`${encodeURIComponent(name)}=${encodeURIComponent(value)}`);
      }
    }
    if (parts.length) target += "?" + parts.join("&");
  }
  const response = await runtime.dispatchFetch(target, {
    method,
    headers,
    body: json === undefined ? undefined : JSON.stringify(json),
  });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  if (status === 204) {
    assert.equal(text, "", `${method} ${path} returns no content`);
    return { status: response.status, body: null };
  }
  const body = JSON.parse(text);
  return raw ? { status: response.status, body, text } : { status: response.status, body };
}

const admin = { project: projectA, key: keyA };
const other = { project: projectB, key: keyB };

const schemaA = {
  orders: {
    database: "main",
    type: "legacy",
    permissions: ['read("any")', 'create("users")', 'update("any")'],
    documentSecurity: false,
    attributes: [
      { key: "total", type: "integer", required: true, position: 0 },
      { key: "customerEmail", type: "string", size: 254, format: "email", position: 1 },
      { key: "apiSecret", type: "string", size: 64, position: 2 },
      { key: "notes", type: "string", size: 4096, position: 3 },
    ],
    indexes: [{ key: "_key_total", attributes: ["total"], position: 0 }],
    records: 1,
  },
  auditLogs: {
    database: "main",
    type: "legacy",
    permissions: ['read("users")'],
    documentSecurity: true,
    attributes: [{ key: "event", type: "string", size: 128, position: 0 }],
    indexes: [],
    records: 1,
  },
  profiles: {
    database: "tables",
    type: "tablesdb",
    permissions: [],
    documentSecurity: true,
    attributes: [
      { key: "owner", type: "relationship", position: 0 },
      { key: "token", type: "string", size: 128, position: 1 },
      { key: "contactEmail", type: "string", size: 254, format: "email", position: 2 },
    ],
    indexes: [{ key: "_key_contactEmail", attributes: ["contactEmail"], position: 0 }],
    records: 0,
  },
};

const schemaB = {
  secrets: {
    database: "main",
    type: "legacy",
    permissions: ['read("any")'],
    documentSecurity: false,
    attributes: [{ key: "password", type: "string", size: 64, position: 0 }],
    indexes: [],
    records: 1,
  },
};

let runtime;
let db;

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

async function key(project, secret, scopes) {
  await db
    .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
    .bind(project, digest(secret), JSON.stringify(scopes))
    .run();
}

async function seedProject(project, definitions) {
  await db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project).run();
  await key(project, project === projectA ? keyA : keyB, fullScopes);
  const databases = new Map(Object.values(definitions).map((definition) => [definition.database, definition.type]));
  for (const [database, type] of databases) {
    await db
      .prepare("INSERT INTO platform_database_catalog(project_id, id, type, response, source_sequence) VALUES(?, ?, ?, ?, 1)")
      .bind(project, database, type, JSON.stringify({ $id: database, name: database, type }))
      .run();
  }
  for (const [collection, definition] of Object.entries(definitions)) {
    await db
      .prepare(
        "INSERT INTO platform_collection_catalog(project_id, database_id, id, source_sequence, response) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        project,
        definition.database,
        collection,
        definition.indexes.length + definition.attributes.length,
        JSON.stringify({
          $id: collection,
          $sequence: definition.indexes.length + definition.attributes.length,
          $createdAt: stamp(),
          $updatedAt: stamp(),
          $permissions: definition.permissions,
          databaseId: definition.database,
          name: collection,
          description: "",
          enabled: true,
          documentSecurity: definition.documentSecurity,
          bytesMax: 65535,
          bytesUsed: 0,
        }),
      )
      .run();
    for (const [position, attribute] of definition.attributes.entries()) {
      await db
        .prepare(
          "INSERT INTO platform_collection_schema(project_id, database_id, collection_id, kind, key, position, definition) VALUES(?, ?, ?, 'attribute', ?, ?, ?)",
        )
        .bind(
          project,
          definition.database,
          collection,
          attribute.key,
          position,
          JSON.stringify({
            key: attribute.key,
            type: attribute.type,
            description: "",
            status: "available",
            error: "",
            required: attribute.required ?? false,
            array: false,
            $createdAt: stamp(),
            $updatedAt: stamp(),
            ...(attribute.size ? { size: attribute.size } : {}),
            ...(attribute.format ? { format: attribute.format } : {}),
          }),
        )
        .run();
    }
    for (const index of definition.indexes) {
      await db
        .prepare(
          "INSERT INTO platform_collection_schema(project_id, database_id, collection_id, kind, key, position, definition) VALUES(?, ?, ?, 'index', ?, ?, ?)",
        )
        .bind(
          project,
          definition.database,
          collection,
          index.key,
          index.position,
          JSON.stringify({
            key: index.key,
            type: "key",
            status: "available",
            error: "",
            attributes: index.attributes,
            orders: [],
            lengths: [],
            $createdAt: stamp(),
            $updatedAt: stamp(),
          }),
        )
        .run();
    }
    for (let record = 0; record < definition.records; record += 1) {
      await db
        .prepare(
          "INSERT INTO platform_data_records(project_id, database_id, collection_id, id, response) VALUES(?, ?, ?, ?, ?)",
        )
        .bind(project, definition.database, collection, `record-${record}`, JSON.stringify({ $id: `record-${record}` }))
        .run();
    }
  }
}

async function seed() {
  await seedProject(projectA, schemaA);
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_review_installations(project_id,id,provider,provider_installation_id,organization,created_at,updated_at) VALUES(?,?,?,?,?,?,?)",
      )
      .bind(projectA, "inst-a", "github", "42954928", projectA, stamp(), stamp()),
    db
      .prepare(
        "INSERT INTO platform_review_repositories(project_id,id,installation_id,provider_repository_id,created_at,updated_at) VALUES(?,?,?,?,?,?)",
      )
      .bind(projectA, "repo-a", "inst-a", "943139433", stamp(), stamp()),
  ]);
  await seedProject(projectB, schemaB);
  await key(projectA, readOnlyKey, ["reviews.read"]);
  await key(projectA, reportsWriterKey, ["reports.write"]);
  await key(projectA, insightsWriterKey, ["insights.write"]);
  await key(projectA, reviewsWriterKey, ["reviews.write"]);
}

function findingShape(findings) {
  return findings.map(({ severity, path, startLine, endLine, category, title }) => ({
    severity,
    path,
    line: startLine,
    endLine,
    category,
    title,
  }));
}

function insightShape(insights) {
  return insights.map(
    ({ type, severity, status, resourceType, resourceId, parentResourceType, parentResourceId, title, summary, ctas }) => ({
      type,
      severity,
      status,
      resourceType,
      resourceId,
      parentResourceType,
      parentResourceId,
      title,
      summary,
      ctas,
    }),
  );
}

try {
  runtime = new Miniflare(options());
  db = await runtime.getD1Database("PLATFORM");
  await seed();

  // --- Create a review from the project schema ------------------------------
  const created = await request("POST", "/reviews", {
    ...admin,
    json: { trigger: "manual" },
    status: 201,
  });
  const review = created.body;
  assert.ok(review.$id);
  assert.equal(review.status, "completed");
  assert.equal(review.trigger, "manual");
  assert.equal(review.strength, "normal");
  assert.equal(review.repositoryId, "");
  assert.equal(review.verdict, "request_changes");
  assert.equal(review.tier, "F");
  assert.equal(review.tierReason, "10 findings are open: 4 critical, 2 major, 3 minor and 1 info.");
  assert.match(
    review.summary,
    /^Analyzed 3 collections, 8 attributes and 2 indexes: 4 critical, 2 major, 3 minor and 1 info across 10 findings\./,
  );
  assert.ok(review.startedAt);
  assert.ok(review.completedAt);
  assert.equal(review.findings.length, 10);
  assert.deepEqual(findingShape(review.findings), expectedFindings);
  assert.deepEqual(review.walkthrough.map((entry) => entry.change), [
    "1 attribute, 0 indexes, 2 findings",
    "4 attributes, 1 index, 6 findings",
    "3 attributes, 1 index, 2 findings",
  ]);
  for (const finding of review.findings) {
    assert.equal(finding.status, "posted");
    assert.equal(finding.providerCommentId, "");
    assert.equal(finding.dropReason, "");
    assert.ok(finding.body.length > 0);
    assert.ok(finding.suggestion.length > 0);
  }
  passed("review_create");

  const fetched = await request("GET", `/reviews/${review.$id}`, admin);
  assert.equal(fetched.body.$id, review.$id);
  assert.deepEqual(findingShape(fetched.body.findings), expectedFindings);
  const listed = await request("GET", "/reviews", admin);
  assert.equal(listed.body.total, 1);
  assert.equal(listed.body.reviews[0].$id, review.$id);
  assert.deepEqual(listed.body.reviews[0].findings, []);
  const filtered = await request("GET", "/reviews", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "status", values: ["completed"] })] },
  });
  assert.equal(filtered.body.total, 1);
  passed("review_list_get");

  const events = await request("GET", `/reviews/${review.$id}/events`, {
    ...admin,
    query: { queries: [JSON.stringify({ method: "orderAsc", attribute: "$sequence" })] },
  });
  assert.equal(events.body.total, 3);
  assert.deepEqual(events.body.events.map((event) => event.type), [
    "review.queued",
    "review.processing",
    "review.completed",
  ]);
  assert.deepEqual(events.body.events[2].data, { verdict: "request_changes", tier: "F", findings: 10 });
  passed("review_status_transitions");

  // --- Update and delete a review ------------------------------------------
  const updated = await request("PATCH", `/reviews/${review.$id}`, {
    ...admin,
    json: { summary: "Edited by the proof.", verdict: "approve", tier: "A", tierReason: "Manual regrade." },
  });
  assert.equal(updated.body.summary, "Edited by the proof.");
  assert.equal(updated.body.verdict, "approve");
  assert.equal(updated.body.tier, "A");
  assert.equal(updated.body.tierReason, "Manual regrade.");
  assert.equal(updated.body.findings.length, 10);
  const badTier = await request("PATCH", `/reviews/${review.$id}`, {
    ...admin,
    json: { tier: "Z" },
    status: 400,
  });
  assert.equal(badTier.body.type, "general_argument_invalid");
  const statusEdit = await request("PATCH", `/reviews/${review.$id}`, {
    ...admin,
    json: { status: "failed" },
    status: 400,
  });
  assert.equal(statusEdit.body.type, "general_argument_invalid");
  const missingReview = await request("PATCH", "/reviews/missing-review", {
    ...admin,
    json: { summary: "Nope." },
    status: 404,
  });
  assert.equal(missingReview.body.type, "review_not_found");
  passed("review_update");

  // --- Determinism ---------------------------------------------------------
  const secondReview = await request("POST", "/reviews", { ...admin, json: {}, status: 201 });
  assert.notEqual(secondReview.body.$id, review.$id);
  assert.deepEqual(findingShape(secondReview.body.findings), expectedFindings);
  assert.equal(secondReview.body.summary, created.body.summary);
  assert.equal(secondReview.body.tier, "F");
  passed("review_deterministic");

  await request("DELETE", `/reviews/${secondReview.body.$id}`, { ...admin, status: 204 });
  const deleted = await request("GET", `/reviews/${secondReview.body.$id}`, { ...admin, status: 404 });
  assert.equal(deleted.body.type, "review_not_found");
  await request("DELETE", `/reviews/${secondReview.body.$id}`, { ...admin, status: 404 });
  const eventsGone = await db
    .prepare("SELECT count(*) AS total FROM platform_review_events WHERE project_id=?1 AND review_id=?2")
    .bind(projectA, secondReview.body.$id)
    .first();
  assert.equal(eventsGone.total, 0, "deleting a review cascades its events");
  passed("review_delete");

  // --- Advisor report and suggestions --------------------------------------
  const reportResponse = await request("POST", "/reports", {
    ...admin,
    json: { type: "databaseAnalyzer", title: "Schema analysis" },
    status: 201,
  });
  const report = reportResponse.body;
  assert.ok(report.$id);
  assert.equal(report.type, "databaseAnalyzer");
  assert.equal(report.title, "Schema analysis");
  assert.equal(report.targetType, "databases");
  assert.equal(report.target, projectA);
  assert.deepEqual(report.categories, ["performance", "schema", "security"]);
  assert.match(report.summary, /^Analyzed 3 collections, 8 attributes and 2 indexes:/);
  assert.ok(report.analyzedAt);
  assert.equal(report.insights.length, 10);
  assert.deepEqual(
    report.insights.map((insight) => [insight.severity, insight.type, insight.resourceType, insight.resourceId]),
    [
      ["critical", "databasePerformance", "collections", "orders"],
      ["critical", "databasePerformance", "collections", "orders"],
      ["critical", "databasePerformance", "attributes", "apiSecret"],
      ["critical", "databasePerformance", "columns", "token"],
      ["warning", "databaseIndex", "collections", "auditLogs"],
      ["warning", "databasePerformance", "collections", "orders"],
      ["info", "databasePerformance", "collections", "auditLogs"],
      ["info", "databasePerformance", "attributes", "notes"],
      ["info", "tablesDBIndex", "columns", "owner"],
      ["info", "databaseIndex", "attributes", "customerEmail"],
    ],
  );
  const indexInsight = report.insights.find((insight) => insight.type === "databaseIndex" && insight.resourceId === "auditLogs");
  assert.deepEqual(indexInsight.ctas, [
    {
      label: "Create an index on auditLogs",
      service: "databases",
      method: "createIndex",
      params: { databaseId: "main", collectionId: "auditLogs" },
    },
  ]);
  const tableInsight = report.insights.find((insight) => insight.type === "tablesDBIndex");
  assert.deepEqual(tableInsight.ctas[0].params, { databaseId: "tables", tableId: "profiles" });
  assert.equal(report.insights[0].ctas.length, 0, "a permission finding has no index CTA");
  assert.equal(report.insights[0].parentResourceType, "databases");
  assert.equal(report.insights[0].parentResourceId, "main");
  passed("advisor_report_create");

  const fetchedReport = await request("GET", `/reports/${report.$id}`, admin);
  assert.equal(fetchedReport.body.$id, report.$id);
  assert.deepEqual(insightShape(fetchedReport.body.insights), insightShape(report.insights));
  const listedReports = await request("GET", "/reports", admin);
  assert.equal(listedReports.body.total, 1);
  assert.equal(listedReports.body.reports[0].insights.length, 10);
  const reportInsights = await request("GET", `/reports/${report.$id}/insights`, {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "severity", values: ["critical"] })] },
  });
  assert.equal(reportInsights.body.total, 4);
  const oneInsight = await request("GET", `/reports/${report.$id}/insights/${report.insights[0].$id}`, admin);
  assert.equal(oneInsight.body.reportId, report.$id);
  passed("advisor_report_read");

  const secondReport = await request("POST", "/reports", { ...admin, json: {}, status: 201 });
  assert.equal(secondReport.body.title, "Database analysis");
  assert.deepEqual(insightShape(secondReport.body.insights), insightShape(report.insights));
  passed("advisor_deterministic");

  // --- Insight status transitions ------------------------------------------
  const insightId = report.insights[0].$id;
  const dismissed = await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    ...admin,
    json: { status: "dismissed" },
  });
  assert.equal(dismissed.body.status, "dismissed");
  assert.ok(dismissed.body.dismissedAt);
  const dismissedList = await request("GET", `/reports/${report.$id}/insights`, {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "status", values: ["dismissed"] })] },
  });
  assert.equal(dismissedList.body.total, 1);
  const active = await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    ...admin,
    json: { status: "active" },
  });
  assert.equal(active.body.status, "active");
  assert.equal(active.body.dismissedAt, null);
  assert.equal(active.body.dismissedBy, "");
  const badStatus = await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    ...admin,
    json: { status: "hidden" },
    status: 400,
  });
  assert.equal(badStatus.body.type, "general_argument_invalid");
  const missingInsight = await request("PATCH", `/reports/${report.$id}/insights/missing/status`, {
    ...admin,
    json: { status: "dismissed" },
    status: 404,
  });
  assert.equal(missingInsight.body.type, "insight_not_found");
  passed("advisor_insight_status");

  // --- Isolation -----------------------------------------------------------
  const foreignReviews = await request("GET", "/reviews", other);
  assert.equal(foreignReviews.body.total, 0);
  const foreignReview = await request("GET", `/reviews/${review.$id}`, { ...other, status: 404 });
  assert.equal(foreignReview.body.type, "review_not_found");
  const foreignReports = await request("GET", "/reports", other);
  assert.equal(foreignReports.body.total, 0);
  const foreignReport = await request("GET", `/reports/${report.$id}`, { ...other, status: 404 });
  assert.equal(foreignReport.body.type, "report_not_found");

  const otherReview = await request("POST", "/reviews", { ...other, json: {}, status: 201 });
  assert.equal(otherReview.body.findings.length, 3);
  assert.deepEqual(
    findingShape(otherReview.body.findings).map((finding) => [finding.severity, finding.title]),
    [
      ["critical", "Collection `secrets` is publicly readable"],
      ["critical", "Attribute `password` looks sensitive but is not encrypted"],
      ["major", "Collection `secrets` has rows but no index"],
    ],
  );
  const stillOne = await request("GET", "/reviews", admin);
  assert.equal(stillOne.body.total, 1);
  passed("isolation");

  // --- Scopes --------------------------------------------------------------
  const readOnlyCreate = await request("POST", "/reviews", {
    project: projectA,
    key: readOnlyKey,
    json: {},
    status: 401,
  });
  assert.equal(readOnlyCreate.body.type, "general_unauthorized_scope");
  const readOnlyReport = await request("POST", "/reports", {
    project: projectA,
    key: readOnlyKey,
    json: {},
    status: 401,
  });
  assert.equal(readOnlyReport.body.type, "general_unauthorized_scope");
  const reviewsWriter = await request("POST", "/reviews", {
    project: projectA,
    key: reviewsWriterKey,
    json: {},
    status: 201,
  });
  assert.equal(reviewsWriter.body.status, "completed");
  await request("DELETE", `/reviews/${reviewsWriter.body.$id}`, { project: projectA, key: reviewsWriterKey, status: 204 });
  const reportsWriter = await request("POST", "/reports", {
    project: projectA,
    key: reportsWriterKey,
    json: {},
    status: 201,
  });
  const writerCannotDismiss = await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    project: projectA,
    key: reportsWriterKey,
    json: { status: "dismissed" },
    status: 401,
  });
  assert.equal(writerCannotDismiss.body.type, "general_unauthorized_scope");
  const insightsWriter = await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    project: projectA,
    key: insightsWriterKey,
    json: { status: "dismissed" },
  });
  assert.equal(insightsWriter.body.status, "dismissed");
  await request("PATCH", `/reports/${report.$id}/insights/${insightId}/status`, {
    project: projectA,
    key: insightsWriterKey,
    json: { status: "active" },
  });
  await request("DELETE", `/reports/${reportsWriter.body.$id}`, { project: projectA, key: reportsWriterKey, status: 204 });
  passed("scopes");

  // --- Explicit 501s and validation ---------------------------------------
  const token = await request("POST", "/reviews/repositories/repo-a/tokens", {
    secret: reviewSecret,
    json: { projectId: projectA },
    status: 501,
  });
  assert.equal(token.body.type, "general_service_unsupported");
  const lighthouse = await request("POST", "/reports", {
    ...admin,
    json: { type: "lighthouse", title: "Lighthouse" },
    status: 501,
  });
  assert.equal(lighthouse.body.type, "general_service_unsupported");
  const audit = await request("POST", "/reports", {
    ...admin,
    json: { type: "audit", title: "Audit" },
    status: 501,
  });
  assert.equal(audit.body.type, "general_service_unsupported");
  const badPull = await request("POST", "/reviews", {
    ...admin,
    json: { providerPullRequestId: "not-a-number" },
    status: 400,
  });
  assert.equal(badPull.body.type, "general_argument_invalid");
  const unknownReport = await request("POST", "/reports", {
    ...admin,
    json: { type: "unknown" },
    status: 400,
  });
  assert.equal(unknownReport.body.type, "general_argument_invalid");
  passed("explicit_501s");

  // --- Report delete cascades insights ------------------------------------
  await request("DELETE", `/reports/${report.$id}`, { ...admin, status: 204 });
  const insightsLeft = await db
    .prepare("SELECT count(*) AS total FROM platform_insights WHERE project_id=?1 AND report_id=?2")
    .bind(projectA, report.$id)
    .first();
  assert.equal(insightsLeft.total, 0);
  const deletedReport = await request("GET", `/reports/${report.$id}`, { ...admin, status: 404 });
  assert.equal(deletedReport.body.type, "report_not_found");
  passed("advisor_report_delete");

  // The edited review is still readable after all the report work.
  const finalReview = await request("GET", `/reviews/${review.$id}`, admin);
  assert.equal(finalReview.body.summary, "Edited by the proof.");
  assert.equal(finalReview.body.findings.length, 10);

  process.stdout.write(
    JSON.stringify({
      suite: "reviews-engine-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime?.dispose();
}