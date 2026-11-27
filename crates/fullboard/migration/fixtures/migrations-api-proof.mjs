// Usage: node crates/fullboard/migration/fixtures/migrations-api-proof.mjs <worker bundle directory>
//
// Starts the built Worker in Miniflare, applies every D1 migration to a fresh in-memory database, and
// drives the `/v1/migrations` API through the real HTTP routes:
//   * JSON import -> list rows -> JSON export -> download -> re-import into a second table
//   * CSV import -> CSV export -> download
//   * cursor, offset and total pagination of the migration list
//   * internal-file ownership failure and cross-project isolation
//   * scope enforcement
//   * explicit external-provider job failure and 501 report
//   * provider destination policy: private/reserved/mapped destinations refused
//   * provider credentials only in the POST body or the credentials header, never a query string
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle] = process.argv.slice(2);
if (!bundle) {
  throw new Error("Usage: node migrations-api-proof.mjs <worker bundle directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const project = "migration-proof";
const other = "migration-proof-other";
const consoleProject = "console";
const key = "standard_synthetic_migration_proof_key";
const readOnlyKey = "standard_synthetic_migration_read_key";
const otherKey = "standard_synthetic_other_project_key";
const migrationsOnlyKey = "standard_synthetic_migration_only_key";
const database = "migration-db";
const table = "migration-items";
const copy = "migration-copy";
const csvTable = "migration-csv";
const bucket = "migration-files";
const scenarios = [];

function splitSql(sql) {
  const statements = [];
  let start = 0;
  let quote = null;
  let lineComment = false;
  let blockComment = false;
  const blocks = [];
  let word = "";
  const flushWord = () => {
    if (!word) return;
    const upper = word.toUpperCase();
    if (upper === "BEGIN" || upper === "CASE") blocks.push(upper);
    else if (upper === "END" && blocks.length) blocks.pop();
    word = "";
  };
  const push = (text) => {
    const bare = text.replace(/--[^\n]*/g, "").replace(/\/\*[\s\S]*?\*\//g, "").trim();
    if (bare) statements.push(text.trim());
  };
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    const next = sql[index + 1];
    if (lineComment) {
      if (character === "\n") lineComment = false;
      continue;
    }
    if (blockComment) {
      if (character === "*" && next === "/") {
        blockComment = false;
        index += 1;
      }
      continue;
    }
    if (quote) {
      if (character === quote) {
        if (sql[index + 1] === quote) index += 1;
        else quote = null;
      }
      continue;
    }
    if (character === "-" && next === "-") {
      lineComment = true;
      index += 1;
      continue;
    }
    if (character === "/" && next === "*") {
      blockComment = true;
      index += 1;
      continue;
    }
    if (character === "'" || character === '"' || character === "`") {
      flushWord();
      quote = character;
      continue;
    }
    if (/[A-Za-z_]/.test(character)) {
      word += character;
      continue;
    }
    flushWord();
    if (character === ";" && blocks.length === 0) {
      push(sql.slice(start, index + 1));
      start = index + 1;
    }
  }
  flushWord();
  push(sql.slice(start));
  return statements;
}

async function applyMigrations(db) {
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    for (const statement of splitSql(readFileSync(resolve(migrations, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
}

const passed = (scenario) => {
  scenarios.push({ id: "migrations-api-proof:" + scenario, status: "passed" });
};

const fullScopes = [
  "migrations.read",
  "migrations.write",
  "databases.read",
  "databases.write",
  "tables.read",
  "tables.write",
  "columns.read",
  "columns.write",
  "collections.read",
  "collections.write",
  "rows.read",
  "rows.write",
  "documents.read",
  "documents.write",
  "buckets.read",
  "buckets.write",
  "files.read",
  "files.write",
  // A user import needs users.write to be created or retried
  // (Migrations/Http/Migrations/Action.php SCOPES).
  "users.read",
  "users.write",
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
    queueProducers: { EVENTS: "migrations-proof-events" },
    queueConsumers: { "migrations-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-migration-proof-key",
    },
  }),
);

const digest = (value) => createHash("sha256").update(value).digest("hex");

let workerPromise;
async function tick(times = 1) {
  const worker = await (workerPromise ??= runtime.getWorker());
  for (let index = 0; index < times; index += 1) {
    await worker.scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  }
}

async function call(method, path, options = {}) {
  const {
    json,
    body: inputBody,
    contentType,
    status = 200,
    projectId = project,
    apiKey = key,
    headers: extraHeaders,
    raw = false,
    defer = false,
  } = options;
  const headers = { "x-appwrite-project": projectId };
  if (apiKey) {
    headers["x-appwrite-key"] = apiKey;
  }
  if (extraHeaders) {
    Object.assign(headers, extraHeaders);
  }
  let body = inputBody;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    headers["content-type"] = contentType;
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  if (response.status !== status) {
    const text = await response.text();
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  if (raw) {
    return response;
  }
  const text = await response.text();
  const model = text ? JSON.parse(text) : null;
  if (!defer && method === "PATCH" && path.startsWith("/migrations/") && response.status === 204) {
    await tick();
    return null;
  }
  if (!defer && method === "POST" && path.startsWith("/migrations/") && response.status === 202 && model?.$id) {
    await tick();
    return call("GET", `/migrations/${model.$id}`, { projectId, apiKey });
  }
  return model;
}

let uploadSequence = 0;
async function upload(filename, bytes, { fileId, bucketId = bucket, apiKey = key, projectId = project } = {}) {
  uploadSequence += 1;
  fileId ??= "migration-file-" + uploadSequence;
  const boundary = "fullboard-migration-proof-" + uploadSequence;
  const payload = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}\r\n` +
        `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  const model = await call("POST", `/storage/buckets/${bucketId}/files`, {
    body: payload,
    contentType: `multipart/form-data; boundary=${boundary}`,
    status: 201,
    apiKey,
    projectId,
  });
  return { fileId, model };
}

const query = (method, attribute, values) => {
  const wire = { method };
  if (attribute) {
    wire.attribute = attribute;
  }
  if (values !== undefined) {
    wire.values = values;
  }
  return JSON.stringify(wire);
};

async function listMigrations(entries, extra = {}) {
  const params = new URLSearchParams(extra);
  for (const entry of entries) {
    params.append("queries[]", entry);
  }
  return call("GET", "/migrations?" + params.toString());
}

async function rows(databaseId, tableId, entries = []) {
  const params = new URLSearchParams();
  for (const entry of entries) {
    params.append("queries[]", entry);
  }
  return call("GET", `/tablesdb/${databaseId}/tables/${tableId}/rows?` + params.toString());
}

async function createTable(tableId) {
  const response = await call("POST", `/tablesdb/${database}/tables`, {
    status: 201,
    json: { tableId, name: tableId },
  });
  assert.equal(response.$id, tableId);
  for (const [suffix, body] of [
    ["string", { key: "name", size: 128, required: true }],
    ["integer", { key: "age", min: 0, max: 200, required: true }],
  ]) {
    const column = await call("POST", `/tablesdb/${database}/tables/${tableId}/columns/${suffix}`, {
      status: 202,
      json: body,
    });
    assert.equal(column.key, body.key);
  }
}

async function download(bucketId, fileId) {
  const response = await call("GET", `/storage/buckets/${bucketId}/files/${fileId}/download`, {
    raw: true,
    status: 200,
  });
  return Buffer.from(await response.arrayBuffer());
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const r2 = await runtime.getR2Bucket("FILES");
  await applyMigrations(db);

  const timestamp = new Date("2026-01-01T00:00:00.000Z").toISOString();
  await db.batch([
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(other),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest(key), JSON.stringify(fullScopes)),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest(readOnlyKey), JSON.stringify(["migrations.read"])),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest(migrationsOnlyKey), JSON.stringify(["migrations.read", "migrations.write"])),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(other, digest(otherKey), JSON.stringify(["migrations.read", "migrations.write"])),
    db
      .prepare(
        "INSERT INTO platform_storage_buckets(project_id,id,generation,policy_revision,response) VALUES(?,?,?,?,?)",
      )
      .bind(
        consoleProject,
        "default",
        "console-default-generation",
        0,
        JSON.stringify({
          $id: "default",
          name: "Default",
          $createdAt: timestamp,
          $updatedAt: timestamp,
          $permissions: [],
          enabled: true,
          fileSecurity: false,
          totalSize: 0,
        }),
      ),
    db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,revision,actor_id,response) VALUES(?,?,?,?,?,?,?,?,?,?)",
      )
      .bind(
        consoleProject,
        "default",
        "console-default-generation",
        "console-upload",
        "fullboard/migrations/console-upload",
        "ready",
        0,
        0,
        "console-user",
        JSON.stringify({ $id: "console-upload", sizeActual: 24, sizeOriginal: 24 }),
      ),
  ]);

  await call("POST", "/databases", { status: 201, json: { databaseId: database, name: "Migration proof" } });
  await createTable(table);
  await createTable(copy);
  await createTable(csvTable);
  await call("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId: bucket,
      name: "Migration files",
      maximumFileSize: 2_000_000,
      allowedFileExtensions: ["json", "csv"],
      encryption: false,
      antivirus: false,
      compression: "none",
    },
  });

  // 1. JSON import creates the reference rows and reports one success per row.
  const json = Buffer.from(
    JSON.stringify([
      { $id: "json-one", name: "Ada", age: 36 },
      { $id: "json-two", name: "Grace", age: 44 },
      { $id: "json-three", name: "Linus", age: 54 },
    ]),
  );
  const jsonUpload = await upload("documents.json", json);
  const jsonImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: { bucketId: bucket, fileId: jsonUpload.fileId, databaseId: database, collectionId: table },
  });
  assert.equal(jsonImport.status, "completed");
  assert.equal(jsonImport.stage, "finished");
  assert.equal(jsonImport.source, "JSON");
  assert.equal(jsonImport.destination, "Appwrite");
  assert.deepEqual(jsonImport.resources, ["database", "table", "index", "column", "row"]);
  assert.equal(jsonImport.resourceId, table);
  assert.equal(jsonImport.parentResourceId, database);
  assert.equal(jsonImport.parentResourceType, "database");
  assert.equal(jsonImport.statusCounters.row.success, 3);
  assert.equal(jsonImport.statusCounters.row.pending, 0);
  assert.equal(jsonImport.resourceData.row.success, "3");
  assert.deepEqual(jsonImport.errors, []);

  const imported = await rows(database, table, [query("limit", undefined, [10])]);
  assert.equal(imported.total, 3);
  assert.deepEqual(
    imported.rows.map((row) => [row.$id, row.name, row.age]).sort(),
    [
      ["json-one", "Ada", 36],
      ["json-three", "Linus", 54],
      ["json-two", "Grace", 44],
    ].sort(),
  );
  passed("json_import");

  // 2. JSON export produces the reference archive: an array of rows with internals and attributes.
  const jsonExport = await call("POST", "/migrations/json/exports", {
    status: 202,
    json: { databaseId: database, collectionId: table, filename: "round-trip" },
  });
  assert.equal(jsonExport.status, "completed");
  assert.equal(jsonExport.destination, "JSON");
  assert.equal(jsonExport.options.bucketId, "default");
  assert.ok(jsonExport.options.fileId);
  assert.equal(jsonExport.statusCounters.row.success, 3);

  const archive = JSON.parse((await download("default", jsonExport.options.fileId)).toString("utf8"));
  assert.equal(archive.length, 3);
  assert.deepEqual(Object.keys(archive[0]), [
    "$id",
    "$permissions",
    "$createdAt",
    "$updatedAt",
    "name",
    "age",
  ]);
  assert.deepEqual(
    archive.map((row) => [row.$id, row.name, row.age]).sort(),
    [
      ["json-one", "Ada", 36],
      ["json-three", "Linus", 54],
      ["json-two", "Grace", 44],
    ].sort(),
  );
  passed("json_export_layout");

  // 3. The exported archive imports again, into another table, through the internal bucket path.
  const roundTrip = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: "default",
      fileId: jsonExport.options.fileId,
      databaseId: database,
      collectionId: copy,
      internalFile: true,
    },
  });
  assert.equal(roundTrip.status, "completed");
  assert.equal(roundTrip.statusCounters.row.success, 3);
  const copied = await rows(database, copy, [query("limit", undefined, [10])]);
  assert.equal(copied.total, 3);
  assert.deepEqual(
    copied.rows.map((row) => [row.$id, row.name, row.age]).sort(),
    archive.map((row) => [row.$id, row.name, row.age]).sort(),
  );
  passed("json_round_trip");

  // 4. CSV import converts typed columns and CSV export reproduces the reference header.
  const csv = Buffer.from("$id,name,age\ncsv-one,Marie,31\ncsv-two,Niels,47\n");
  const csvUpload = await upload("documents.csv", csv);
  const csvImport = await call("POST", "/migrations/csv/imports", {
    status: 202,
    json: { bucketId: bucket, fileId: csvUpload.fileId, databaseId: database, collectionId: csvTable },
  });
  assert.equal(csvImport.status, "completed");
  assert.equal(csvImport.source, "CSV");
  assert.equal(csvImport.statusCounters.row.success, 2);
  const csvRows = await rows(database, csvTable, [query("limit", undefined, [10])]);
  assert.equal(csvRows.total, 2);
  const csvExport = await call("POST", "/migrations/csv/exports", {
    status: 202,
    json: { databaseId: database, collectionId: csvTable, filename: "csv-round-trip" },
  });
  assert.equal(csvExport.status, "completed");
  assert.equal(csvExport.destination, "CSV");
  const exportedCsv = (await download("default", csvExport.options.fileId)).toString("utf8");
  const csvLines = exportedCsv.trim().split("\n");
  assert.equal(csvLines[0], "$id,$permissions,$createdAt,$updatedAt,name,age");
  assert.deepEqual(csvLines[1].split(",").slice(-2), ["Marie", "31"]);
  assert.deepEqual(csvLines[2].split(",").slice(-2), ["Niels", "47"]);
  passed("csv_import_export");

  // 5. Pagination: cursor after the second ordered migration, offset, and total=false.
  const firstPage = await listMigrations([
    query("orderAsc", "$sequence"),
    query("limit", undefined, [2]),
  ]);
  assert.equal(firstPage.total, 5);
  assert.equal(firstPage.migrations.length, 2);
  const secondPage = await listMigrations([
    query("orderAsc", "$sequence"),
    query("limit", undefined, [2]),
    query("cursorAfter", undefined, [{ $id: firstPage.migrations[1].$id }]),
  ]);
  assert.equal(secondPage.total, 5);
  assert.equal(secondPage.migrations.length, 2);
  const firstIds = new Set(firstPage.migrations.map((migration) => migration.$id));
  assert.ok(secondPage.migrations.every((migration) => !firstIds.has(migration.$id)));
  const lastPage = await listMigrations([
    query("orderAsc", "$sequence"),
    query("limit", undefined, [2]),
    query("offset", undefined, [4]),
  ]);
  assert.equal(lastPage.migrations.length, 1);
  const noTotal = await listMigrations([query("limit", undefined, [10])], { total: "false" });
  assert.equal(noTotal.total, 0);
  assert.equal(noTotal.migrations.length, 5);
  const filtered = await listMigrations([query("equal", "source", ["JSON"])]);
  assert.equal(filtered.total, 2);
  const missingCursor = await call(
    "GET",
    "/migrations?" +
      new URLSearchParams([["queries[]", query("cursorAfter", undefined, [{ $id: "missing-cursor" }])]]).toString(),
    { status: 400 },
  );
  assert.equal(missingCursor.type, "general_cursor_not_found");
  passed("pagination");

  // 6. Internal-file ownership: a key cannot import a console user's upload.
  const denied = await call("POST", "/migrations/json/imports", {
    status: 404,
    json: {
      bucketId: "default",
      fileId: "console-upload",
      databaseId: database,
      collectionId: table,
      internalFile: true,
    },
  });
  assert.equal(denied.type, "storage_file_not_found");
  const crossProject = await call("GET", `/migrations/${jsonImport.$id}`, {
    status: 404,
    apiKey: otherKey,
    projectId: other,
  });
  assert.equal(crossProject.type, "migration_not_found");
  passed("ownership_and_isolation");

  // 7. A key with only migrations.read cannot create an import.
  const scopeDenied = await call("POST", "/migrations/csv/imports", {
    status: 401,
    apiKey: readOnlyKey,
    json: { bucketId: bucket, fileId: csvUpload.fileId, databaseId: database, collectionId: csvTable },
  });
  assert.equal(scopeDenied.type, "general_unauthorized_scope");
  assert.match(scopeDenied.message, /migrations\.write/);
  passed("scope_enforcement");

  // 8. External providers create a durable failed job and never fake imported data.
  const provider = await call("POST", "/migrations/appwrite", {
    status: 202,
    json: {
      resources: ["user"],
      endpoint: "https://source.example.com/v1",
      projectId: "source-project",
      apiKey: "source-key",
    },
  });
  assert.equal(provider.status, "failed");
  assert.equal(provider.stage, "finished");
  assert.equal(provider.source, "Appwrite");
  assert.equal(provider.destination, "Appwrite");
  assert.equal(provider.errors.length, 1);
  const providerError = JSON.parse(provider.errors[0]);
  assert.equal(providerError.code, 400);
  assert.match(providerError.message, /Unable to connect to the migration source/);
  const providerList = await listMigrations([query("equal", "status", ["failed"])]);
  assert.ok(providerList.migrations.some((migration) => migration.$id === provider.$id));

  const report = await call("GET", "/migrations/appwrite/report?resources[]=user", {
    status: 501,
    headers: {
      "x-appwrite-migration-credentials": JSON.stringify({
        endpoint: "https://source.example.com/v1",
        projectID: "source-project",
        key: "source-key",
      }),
    },
  });
  assert.equal(report.type, "general_service_unsupported");
  assert.match(report.message, /outbound network access/);
  passed("external_provider_status");

  // 9. Retry keeps the honest failed state, delete removes it, and delete is project-scoped.
  // A key must hold the creation gate of every imported resource to retry, as
  // the frozen reference answers (Action.php:119).
  const ungated = await call("PATCH", `/migrations/${provider.$id}`, { status: 401, apiKey: migrationsOnlyKey });
  assert.equal(ungated.type, "general_unauthorized_scope");
  assert.equal(ungated.message, 'API key missing scopes (["users.write"])');
  await call("PATCH", `/migrations/${provider.$id}`, { status: 204 });
  const retried = await call("GET", `/migrations/${provider.$id}`);
  assert.equal(retried.status, "failed");
  assert.equal(JSON.parse(retried.errors[0]).code, 400);

  await call("DELETE", `/migrations/${provider.$id}`, { status: 204 });
  const removed = await call("GET", `/migrations/${provider.$id}`, { status: 404 });
  assert.equal(removed.type, "migration_not_found");
  const afterDelete = await listMigrations([]);
  assert.equal(afterDelete.total, 5);
  passed("retry_and_delete");

  // 10. Idempotence after a partial failure. A JSON/CSV batch that fails on one row can be retried:
  // the rows already created stay single, counters keep describing the same batch, and the job stays
  // resumable. An export that failed because it matched nothing resumes after matching data arrives.
  const countersTotal = (job) => {
    const counters = job.statusCounters.row ?? job.statusCounters.document ?? {};
    return ["pending", "success", "error", "skip", "processing", "warning"]
      .map((status) => counters[status] ?? 0)
      .reduce((total, count) => total + count, 0);
  };
  const retryJson = "migration-retry-json";
  const retryCsv = "migration-retry-csv";
  const retryExport = "migration-retry-export";
  await createTable(retryJson);
  await createTable(retryCsv);
  await createTable(retryExport);

  const partialJson = Buffer.from(
    JSON.stringify([
      { $id: "retry-json-a", name: "Alpha", age: 1 },
      { $id: "retry-json-b", name: "Beta", age: 2 },
      { $id: "not a valid id", name: "Broken", age: 3 },
    ]),
  );
  const partialJsonUpload = await upload("partial.json", partialJson);
  const partialJsonImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: bucket,
      fileId: partialJsonUpload.fileId,
      databaseId: database,
      collectionId: retryJson,
      onDuplicate: "skip",
    },
  });
  assert.equal(partialJsonImport.status, "failed");
  assert.equal(partialJsonImport.stage, "finished");
  assert.equal(partialJsonImport.statusCounters.row.success, 2);
  assert.equal(partialJsonImport.statusCounters.row.error, 1);
  assert.equal(countersTotal(partialJsonImport), 3);
  const partialJsonRows = await rows(database, retryJson, [query("limit", undefined, [10])]);
  assert.equal(partialJsonRows.total, 2);

  await call("PATCH", `/migrations/${partialJsonImport.$id}`, { status: 204 });
  const jsonRetryOne = await call("GET", `/migrations/${partialJsonImport.$id}`);
  assert.equal(jsonRetryOne.status, "failed");
  assert.equal(jsonRetryOne.statusCounters.row.success, 0);
  assert.equal(jsonRetryOne.statusCounters.row.skip, 2);
  assert.equal(jsonRetryOne.statusCounters.row.error, 1);
  assert.equal(countersTotal(jsonRetryOne), 3);
  assert.ok(jsonRetryOne.$updatedAt >= partialJsonImport.$updatedAt);
  const jsonAfterRetry = await rows(database, retryJson, [query("limit", undefined, [10])]);
  assert.equal(jsonAfterRetry.total, 2, "a retried JSON import never duplicates rows");

  await call("PATCH", `/migrations/${partialJsonImport.$id}`, { status: 204 });
  const jsonRetryTwo = await call("GET", `/migrations/${partialJsonImport.$id}`);
  assert.deepEqual(jsonRetryTwo.statusCounters, jsonRetryOne.statusCounters);
  assert.equal((await rows(database, retryJson, [query("limit", undefined, [10])])).total, 2);
  passed("json_import_idempotence");

  const validJson = Buffer.from(
    JSON.stringify([
      { $id: "retry-json-a", name: "Alpha", age: 1 },
      { $id: "retry-json-b", name: "Beta", age: 2 },
    ]),
  );
  const validJsonUpload = await upload("valid.json", validJson);
  const jsonSkip = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: bucket,
      fileId: validJsonUpload.fileId,
      databaseId: database,
      collectionId: retryJson,
      onDuplicate: "skip",
    },
  });
  assert.equal(jsonSkip.status, "completed");
  assert.equal(jsonSkip.statusCounters.row.success, 0);
  assert.equal(jsonSkip.statusCounters.row.skip, 2);
  assert.equal(countersTotal(jsonSkip), 2);
  assert.equal((await rows(database, retryJson, [query("limit", undefined, [10])])).total, 2);
  passed("json_import_skip");

  const partialCsv = Buffer.from(
    "$id,name,age\nretry-csv-a,Alpha,1\nretry-csv-b,Beta,2\nretry-csv-c,Broken,not-a-number\nretry-csv-d,Delta,4\n",
  );
  const partialCsvUpload = await upload("partial.csv", partialCsv);
  const partialCsvImport = await call("POST", "/migrations/csv/imports", {
    status: 202,
    json: {
      bucketId: bucket,
      fileId: partialCsvUpload.fileId,
      databaseId: database,
      collectionId: retryCsv,
      onDuplicate: "skip",
    },
  });
  assert.equal(partialCsvImport.status, "failed");
  assert.equal(partialCsvImport.statusCounters.row.success, 3);
  assert.equal(partialCsvImport.statusCounters.row.error, 1);
  assert.equal(countersTotal(partialCsvImport), 4);
  assert.equal((await rows(database, retryCsv, [query("limit", undefined, [10])])).total, 3);

  await call("PATCH", `/migrations/${partialCsvImport.$id}`, { status: 204 });
  const csvRetryOne = await call("GET", `/migrations/${partialCsvImport.$id}`);
  assert.equal(csvRetryOne.status, "failed");
  assert.equal(csvRetryOne.statusCounters.row.success, 0);
  assert.equal(csvRetryOne.statusCounters.row.skip, 3);
  assert.equal(csvRetryOne.statusCounters.row.error, 1);
  assert.equal(countersTotal(csvRetryOne), 4);
  const csvAfterRetry = await rows(database, retryCsv, [query("limit", undefined, [10])]);
  assert.equal(csvAfterRetry.total, 3, "a retried CSV import never duplicates rows");
  assert.deepEqual(
    csvAfterRetry.rows.map((row) => row.$id).sort(),
    ["retry-csv-a", "retry-csv-b", "retry-csv-d"],
  );

  await call("PATCH", `/migrations/${partialCsvImport.$id}`, { status: 204 });
  const csvRetryTwo = await call("GET", `/migrations/${partialCsvImport.$id}`);
  assert.deepEqual(csvRetryTwo.statusCounters, csvRetryOne.statusCounters);
  assert.equal((await rows(database, retryCsv, [query("limit", undefined, [10])])).total, 3);
  passed("csv_import_idempotence");

  const emptyExport = await call("POST", "/migrations/json/exports", {
    status: 202,
    json: {
      databaseId: database,
      collectionId: retryExport,
      filename: "retry-export",
      queries: [query("equal", "name", ["late"])],
    },
  });
  assert.equal(emptyExport.status, "failed");
  assert.equal(emptyExport.stage, "finished");
  assert.match(JSON.parse(emptyExport.errors[0]).message, /No data to export/);

  const late = Buffer.from(JSON.stringify([{ $id: "late-1", name: "late", age: 7 }]));
  const lateUpload = await upload("late.json", late);
  const lateImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: bucket,
      fileId: lateUpload.fileId,
      databaseId: database,
      collectionId: retryExport,
      onDuplicate: "skip",
    },
  });
  assert.equal(lateImport.status, "completed");

  await call("PATCH", `/migrations/${emptyExport.$id}`, { status: 204 });
  const resumedExport = await call("GET", `/migrations/${emptyExport.$id}`);
  assert.equal(resumedExport.status, "completed");
  assert.equal(resumedExport.stage, "finished");
  assert.equal(resumedExport.statusCounters.row.success, 1);
  assert.equal(countersTotal(resumedExport), 1);
  assert.ok(resumedExport.options.fileId);
  const resumedArchive = JSON.parse((await download("default", resumedExport.options.fileId)).toString("utf8"));
  assert.equal(resumedArchive.length, 1);
  assert.equal(resumedArchive[0].$id, "late-1");

  const completedRetry = await call("PATCH", `/migrations/${emptyExport.$id}`, { status: 409 });
  assert.equal(completedRetry.type, "migration_in_progress");
  assert.equal(
    (await rows(database, retryExport, [query("limit", undefined, [10])])).total,
    1,
    "resuming an export never duplicates its rows",
  );
  passed("export_resume");

  // 11. Security review 6 and the storage encryption envelope: an encrypted upload imports
  // through the metadata envelope, an export is stored encrypted with the same envelope, and the
  // exported object downloads back as the plaintext archive.
  const encryptedTable = "migration-encrypted";
  const encryptedCopy = "migration-encrypted-copy";
  const oversizedTable = "migration-oversized";
  await createTable(encryptedTable);
  await createTable(encryptedCopy);
  await createTable(oversizedTable);
  await call("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId: "migration-encrypted",
      name: "Encrypted migration files",
      maximumFileSize: 2_000_000,
      allowedFileExtensions: ["json"],
      encryption: true,
      antivirus: false,
      compression: "none",
    },
  });
  const encryptedJson = Buffer.from(
    JSON.stringify([{ $id: "encrypted-1", name: "Cipher", age: 9 }]),
  );
  const encryptedUpload = await upload("encrypted.json", encryptedJson, { bucketId: "migration-encrypted" });
  assert.equal(encryptedUpload.model.encryption, true);
  assert.ok(encryptedUpload.model.sizeActual > encryptedUpload.model.sizeOriginal);

  const encryptedRow = await db
    .prepare(
      "SELECT object_key FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, "migration-encrypted", encryptedUpload.fileId)
    .first();
  const encryptedHead = await r2.head(encryptedRow.object_key);
  assert.equal(encryptedHead.customMetadata["open-ssl-cipher"], "aes-256-gcm-segmented");
  assert.ok(encryptedHead.customMetadata["open-ssl-key"]);
  const encryptedRaw = Buffer.from(await (await r2.get(encryptedRow.object_key)).arrayBuffer());
  assert.ok(!encryptedRaw.includes(Buffer.from("Cipher")), "stored encrypted upload is not plaintext");
  assert.equal(
    (await download("migration-encrypted", encryptedUpload.fileId)).toString("utf8"),
    encryptedJson.toString("utf8"),
    "storage delivery decrypts the upload",
  );

  const encryptedImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: "migration-encrypted",
      fileId: encryptedUpload.fileId,
      databaseId: database,
      collectionId: encryptedTable,
    },
  });
  assert.equal(encryptedImport.status, "completed");
  assert.equal(encryptedImport.statusCounters.row.success, 1);
  const encryptedRows = await rows(database, encryptedTable, [query("limit", undefined, [10])]);
  assert.equal(encryptedRows.rows[0].name, "Cipher");
  passed("encrypted_import");

  const encryptedExport = await call("POST", "/migrations/json/exports", {
    status: 202,
    json: { databaseId: database, collectionId: encryptedTable, filename: "encrypted-export" },
  });
  assert.equal(encryptedExport.status, "completed");
  const exportedRow = await db
    .prepare(
      "SELECT object_key, response FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = 'default' AND id = ?2",
    )
    .bind(project, encryptedExport.options.fileId)
    .first();
  const exportedModel = JSON.parse(exportedRow.response);
  assert.equal(exportedModel.encryption, true);
  assert.ok(exportedModel.sizeActual > exportedModel.sizeOriginal);
  const exportedHead = await r2.head(exportedRow.object_key);
  assert.equal(exportedHead.customMetadata["open-ssl-cipher"], "aes-256-gcm-segmented");
  assert.ok(exportedHead.customMetadata["open-ssl-version"]);
  const exportedRaw = Buffer.from(await (await r2.get(exportedRow.object_key)).arrayBuffer());
  assert.ok(!exportedRaw.includes(Buffer.from("Cipher")), "stored export is not plaintext");
  const decryptedArchive = JSON.parse((await download("default", encryptedExport.options.fileId)).toString("utf8"));
  assert.equal(decryptedArchive[0].name, "Cipher");
  const encryptedCopyImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: "default",
      fileId: encryptedExport.options.fileId,
      databaseId: database,
      collectionId: encryptedCopy,
      internalFile: true,
    },
  });
  assert.equal(encryptedCopyImport.status, "completed");
  assert.equal((await rows(database, encryptedCopy, [query("limit", undefined, [10])])).rows[0].name, "Cipher");
  passed("encrypted_export_round_trip");

  // 12. Security review 20: the import is bounded before the whole object is read.
  const oversizedKey = "fullboard/migrations/oversized-import";
  const oversizedBytes = Buffer.alloc(20_100_000, 0x20);
  await r2.put(oversizedKey, oversizedBytes);
  const oversizedBucket = await db
    .prepare("SELECT generation FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucket)
    .first();
  await db
    .prepare(
      "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,revision,actor_id,response) VALUES(?,?,?,?,?,'ready',0,0,'',?)",
    )
    .bind(
      project,
      bucket,
      oversizedBucket.generation,
      "oversized-import",
      oversizedKey,
      JSON.stringify({
        $id: "oversized-import",
        sizeOriginal: oversizedBytes.length,
        sizeActual: oversizedBytes.length,
        encryption: false,
      }),
    )
    .run();
  const oversizedImport = await call("POST", "/migrations/json/imports", {
    status: 202,
    json: {
      bucketId: bucket,
      fileId: "oversized-import",
      databaseId: database,
      collectionId: oversizedTable,
    },
  });
  assert.equal(oversizedImport.status, "failed");
  assert.match(JSON.parse(oversizedImport.errors[0]).message, /exceeds the 20000000 byte limit/);
  assert.equal((await rows(database, oversizedTable, [query("limit", undefined, [10])])).total, 0);
  passed("import_size_bound");

  // 13. Security review 12: IPv4-mapped IPv6 source addresses cannot bypass the public-host check.
  for (const endpoint of ["https://[::ffff:127.0.0.1]/v1", "https://[::ffff:7f00:1]/v1", "https://[::ffff:a00:1]/v1"]) {
    const denied = await call("POST", "/migrations/appwrite", {
      status: 400,
      json: { resources: ["user"], endpoint, projectId: "source-project", apiKey: "source-key" },
    });
    assert.equal(denied.type, "general_argument_invalid");
  }
  const mappedReport = await call("GET", "/migrations/appwrite/report?resources[]=user", {
    status: 400,
    headers: {
      "x-appwrite-migration-credentials": JSON.stringify({
        endpoint: "https://[::ffff:7f00:1]/v1",
        projectID: "source-project",
        key: "source-key",
      }),
    },
  });
  assert.equal(mappedReport.type, "general_argument_invalid");
  assert.match(mappedReport.message, /public http or https URL/);
  const mappedDatabase = await call("POST", "/migrations/supabase", {
    status: 400,
    json: {
      resources: ["user"],
      endpoint: "https://source.example.com",
      apiKey: "source-key",
      databaseHost: "::ffff:10.0.0.1",
      username: "postgres",
      password: "secret",
    },
  });
  assert.equal(mappedDatabase.type, "general_argument_invalid");
  passed("mapped_address_rejected");

  // 14. SQL safety: a file row that belongs to another project cannot be used as a migration
  // source, and imported rows always land in the authorized target project.
  const foreignTable = "migration-foreign-target";
  await createTable(foreignTable);
  const foreignBucket = await db
    .prepare("SELECT generation FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucket)
    .first();
  assert.ok(foreignBucket);
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_storage_buckets(project_id,id,generation,policy_revision,response) VALUES(?, 'default', ?, 0, ?)",
      )
      .bind(other, "other-default-generation", JSON.stringify({ $id: "default", enabled: true, encryption: false })),
    db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,revision,actor_id,response) VALUES(?, 'default', ?, 'foreign-file', ?, 'ready', 0, 0, '', ?)",
      )
      .bind(
        other,
        "other-default-generation",
        "fullboard/migrations/foreign-file",
        JSON.stringify({ $id: "foreign-file", sizeActual: 2, sizeOriginal: 2 }),
      ),
  ]);
  const foreign = await call("POST", "/migrations/json/imports", {
    status: 404,
    json: {
      bucketId: "default",
      fileId: "foreign-file",
      databaseId: database,
      collectionId: foreignTable,
      internalFile: true,
    },
  });
  assert.equal(foreign.type, "storage_file_not_found");
  assert.equal((await rows(database, foreignTable, [query("limit", undefined, [10])])).total, 0);
  assert.equal(
    (await db.prepare("SELECT count(*) AS total FROM platform_data_records WHERE project_id = ?1").bind("console").first())
      .total,
    0,
    "an import never writes rows under the source file's project",
  );
  passed("foreign_source_rejected");

  // 15. A6: POST returns 202 before the transfer; the Cron claims one bounded batch at a time.
  const batchTable = "migration-batch";
  await createTable(batchTable);
  const batchRows = Array.from({ length: 250 }, (_, index) => ({
    $id: "batch-" + String(index).padStart(3, "0"),
    name: "Row " + index,
    age: index % 100,
  }));
  const batchUpload = await upload("batch.json", Buffer.from(JSON.stringify(batchRows)));
  const started = Date.now();
  const createdBatch = await call("POST", "/migrations/json/imports", {
    status: 202,
    defer: true,
    json: {
      bucketId: bucket,
      fileId: batchUpload.fileId,
      databaseId: database,
      collectionId: batchTable,
      onDuplicate: "skip",
    },
  });
  const latency = Date.now() - started;
  assert.ok(latency < 2000, "the 202 response took " + latency + "ms");
  assert.equal(createdBatch.status, "pending");
  assert.equal(createdBatch.stage, "init");
  assert.equal((await rows(database, batchTable, [query("limit", undefined, [300])])).total, 0);

  await tick();
  let batchJob = await call("GET", `/migrations/${createdBatch.$id}`);
  assert.equal(batchJob.status, "pending");
  assert.equal(batchJob.stage, "migrating");
  assert.equal((await rows(database, batchTable, [query("limit", undefined, [300])])).total, 100);

  // Simulate the acknowledgement of the first batch being lost: the progress update committed,
  // but the claim still says processing. The next Cron reclaims it and resumes after row 100.
  await db
    .prepare(
      "UPDATE platform_migrations SET status = 'processing', stage = 'processing', claim_token = 'lost-ack', claim_until_ms = 0 WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project, createdBatch.$id)
    .run();
  await tick();
  batchJob = await call("GET", `/migrations/${createdBatch.$id}`);
  assert.equal(batchJob.status, "pending");
  assert.equal((await rows(database, batchTable, [query("limit", undefined, [300])])).total, 200);

  await tick();
  batchJob = await call("GET", `/migrations/${createdBatch.$id}`);
  assert.equal(batchJob.status, "completed");
  assert.equal(batchJob.stage, "finished");
  assert.equal(batchJob.statusCounters.row.success, 250);
  assert.equal(batchJob.statusCounters.row.pending, 0);
  assert.equal((await rows(database, batchTable, [query("limit", undefined, [300])])).total, 250);

  const replayedCounters = JSON.stringify(batchJob.statusCounters);
  const replayedUpdatedAt = batchJob.$updatedAt;
  await tick();
  const replayed = await call("GET", `/migrations/${createdBatch.$id}`);
  assert.equal(replayed.status, "completed");
  assert.equal(replayed.$updatedAt, replayedUpdatedAt, "a completed job is not claimed again");
  assert.equal(JSON.stringify(replayed.statusCounters), replayedCounters);
  assert.equal((await rows(database, batchTable, [query("limit", undefined, [300])])).total, 250);
  passed("scheduler_claim_batches");

  // 16. R6: an admin console session still needs the project REST/service gate.
  const adminSecret = "synthetic-admin-secret";
  const adminCookie = encodeURIComponent(
    Buffer.from(JSON.stringify({ id: "admin-user", secret: adminSecret })).toString("base64"),
  );
  const nowMs = Date.now();
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES('console','admin-user',1,0,1,'{}',?)",
      )
      .bind(JSON.stringify({ name: "Admin" })),
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES('console','admin-user','admin-session',?,?,?,1)",
      )
      .bind(digest(adminSecret), nowMs, nowMs + 3_600_000),
    db
      .prepare("INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console','migration-team','Migration Team',?,?)")
      .bind(timestamp, timestamp),
    db
      .prepare(
        "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console','migration-admin','migration-team','admin-user','[\"owner\"]',1,?,?,?,?)",
      )
      .bind(timestamp, timestamp, timestamp, timestamp),
    db
      .prepare(
        "UPDATE platform_projects SET project_metadata = json_set(coalesce(project_metadata, '{}'), '$.teamId', 'migration-team'), services = '{}', rest_enabled = 1 WHERE id = ?1",
      )
      .bind(project),
  ]);
  const adminRequest = (query = "") =>
    runtime.dispatchFetch(`http://127.0.0.1/v1/migrations?project=${project}&mode=admin${query}`, {
      headers: { cookie: "a_session_console=" + adminCookie },
    });
  await db.prepare("UPDATE platform_projects SET services = ?1 WHERE id = ?2").bind('{"migrations":false}', project).run();
  const serviceDisabled = await adminRequest();
  assert.equal(serviceDisabled.status, 403);
  assert.equal((await serviceDisabled.json()).type, "general_service_disabled");
  await db
    .prepare("UPDATE platform_projects SET services = '{}', rest_enabled = 0 WHERE id = ?1")
    .bind(project)
    .run();
  const restDisabled = await adminRequest();
  assert.equal(restDisabled.status, 403);
  assert.equal((await restDisabled.json()).type, "general_api_disabled");
  await db.prepare("UPDATE platform_projects SET services = '{}', rest_enabled = 1 WHERE id = ?1").bind(project).run();
  const adminAllowed = await adminRequest();
  assert.equal(adminAllowed.status, 200, await adminAllowed.text());
  passed("admin_flag_gate");

  // 16a. Security review 10/12: every provider destination must be public. Loopback,
  // private, link-local, CGNAT, documentation, multicast and the IPv6 forms that carry an
  // IPv4 destination (mapped, compatible, translated, 6to4) are refused before a request is
  // made, and a public destination still creates the job (the positive control runs against
  // this local Worker).
  const privateDestinations = [
    "http://0.0.0.0/v1",
    "http://127.0.0.1/v1",
    "http://127.0.0.53/v1",
    "http://10.12.0.4/v1",
    "http://172.20.0.1/v1",
    "http://192.168.1.9/v1",
    "http://100.64.0.1/v1",
    "http://169.254.169.254/v1",
    "http://192.0.0.8/v1",
    "http://198.18.0.1/v1",
    "http://224.0.0.1/v1",
    "http://[::1]/v1",
    "http://[::]/v1",
    "http://[fd00::1]/v1",
    "http://[fe80::1]/v1",
    "http://[::ffff:127.0.0.1]/v1",
    "http://[::ffff:7f00:1]/v1",
    "http://[::ffff:10.0.0.1]/v1",
    "http://[64:ff9b::a00:1]/v1",
    "http://[2002:7f00:1::]/v1",
    "http://localhost/v1",
    "http://source.internal/v1",
  ];
  for (const endpoint of privateDestinations) {
    const denied = await call("POST", "/migrations/appwrite", {
      status: 400,
      json: { resources: ["user"], endpoint, projectId: "source-project", apiKey: "source-key" },
    });
    assert.equal(denied.type, "general_argument_invalid", endpoint);
    assert.match(denied.message, /public http or https URL|private or reserved/, endpoint);
  }
  for (const databaseHost of ["127.0.0.1", "10.0.0.8", "169.254.169.254", "::1", "::ffff:10.0.0.1", "fd00::1", "localhost"]) {
    const denied = await call("POST", "/migrations/supabase", {
      status: 400,
      json: {
        resources: ["user"],
        endpoint: "https://source.example.com",
        apiKey: "source-key",
        databaseHost,
        username: "postgres",
        password: "secret",
      },
    });
    assert.equal(denied.type, "general_argument_invalid", databaseHost);
    assert.match(denied.message, /public hostname or address|private or reserved/, databaseHost);
  }
  // An unresolved public name is kept for the connection-time check, like the reference; a
  // public literal database address is accepted. Both reach the honest failed job because
  // provider outbound access is disabled in this deployment.
  const publicSource = await call("POST", "/migrations/supabase", {
    status: 202,
    json: {
      resources: ["user"],
      endpoint: "https://source.example.com",
      apiKey: "source-key",
      databaseHost: "93.184.216.34",
      username: "postgres",
      password: "secret",
    },
  });
  assert.equal(publicSource.status, "failed");
  assert.equal(publicSource.source, "Supabase");
  assert.match(JSON.parse(publicSource.errors[0]).message, /Unable to connect to the migration source/);
  passed("provider_destination_policy");

  // 16b. Security review 18: provider credentials never travel in the query string. The report
  // reads them from x-appwrite-migration-credentials; a source parameter in the URL gets the
  // reference validation error instead, and the POST body remains the only create channel.
  const reportCredentials = {
    endpoint: "https://source.example.com/v1",
    projectID: "source-project",
    key: "source-key",
  };
  const queryCredentials = await call(
    "GET",
    "/migrations/appwrite/report?" +
      new URLSearchParams({ "resources[]": "user", ...reportCredentials }).toString(),
    { status: 400 },
  );
  assert.equal(queryCredentials.type, "general_argument_invalid");
  assert.match(queryCredentials.message, /Invalid `endpoint` param/);
  assert.match(queryCredentials.message, /query string/);

  const missingCredentials = await call("GET", "/migrations/appwrite/report?resources[]=user", { status: 400 });
  assert.equal(missingCredentials.type, "general_argument_invalid");
  assert.match(missingCredentials.message, /Invalid `endpoint` param/);

  const headerReport = await call("GET", "/migrations/appwrite/report?resources[]=user", {
    status: 501,
    headers: { "x-appwrite-migration-credentials": JSON.stringify(reportCredentials) },
  });
  assert.equal(headerReport.type, "general_service_unsupported");
  assert.match(headerReport.message, /outbound network access/);

  const headerPrivate = await call("GET", "/migrations/appwrite/report?resources[]=user", {
    status: 400,
    headers: {
      "x-appwrite-migration-credentials": JSON.stringify({ ...reportCredentials, endpoint: "http://169.254.169.254/v1" }),
    },
  });
  assert.equal(headerPrivate.type, "general_argument_invalid");
  assert.match(headerPrivate.message, /public http or https URL|private or reserved/);

  const headerInvalid = await call("GET", "/migrations/appwrite/report?resources[]=user", {
    status: 400,
    headers: { "x-appwrite-migration-credentials": JSON.stringify({ ...reportCredentials, projectID: "not a valid id" }) },
  });
  assert.equal(headerInvalid.type, "general_argument_invalid");
  assert.match(headerInvalid.message, /Invalid `projectID` param/);

  const queryString = new URLSearchParams({
    endpoint: "https://source.example.com/v1",
    projectId: "source-project",
    apiKey: "source-key",
  }).toString();
  const postWithQueryCredentials = await call("POST", "/migrations/appwrite?" + queryString, {
    status: 400,
    json: { resources: ["user"], endpoint: "https://source.example.com/v1", projectId: "source-project", apiKey: "source-key" },
  });
  assert.equal(postWithQueryCredentials.type, "general_argument_invalid");
  assert.match(postWithQueryCredentials.message, /query string/);

  const postQueryOnly = await call("POST", "/migrations/appwrite?" + queryString, {
    status: 400,
    json: { resources: ["user"] },
  });
  assert.equal(postQueryOnly.type, "general_argument_invalid");
  assert.match(postQueryOnly.message, /query string/);
  passed("provider_credentials_post_only");

  const afterAll = await listMigrations([query("limit", undefined, [50])]);
  assert.equal(afterAll.total, 16);

  // 17. P-05: the total follows the reference 5,000-row cap instead of counting an unbounded set.
  await db
    .prepare(
      `WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5001)
       INSERT INTO platform_migrations
         (project_id,id,sequence,status,stage,source,destination,resource_id,parent_resource_id,
          created_at,updated_at,idempotency_key,response)
       SELECT ?1, 'cap-' || x, x, 'completed', 'finished', 'JSON', 'Appwrite', '', '',
              '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'cap-' || x,
              json_object(
                '$id', 'cap-' || x, '$createdAt', '2026-01-01T00:00:00.000Z',
                '$updatedAt', '2026-01-01T00:00:00.000Z', 'status', 'completed',
                'stage', 'finished', 'source', 'JSON', 'destination', 'Appwrite',
                'resources', json('[]'), 'resourceId', '', 'resourceInternalId', '',
                'resourceType', '', 'parentResourceId', '', 'parentResourceInternalId', '',
                'parentResourceType', '', 'destinationResourceId', '',
                'destinationResourceInternalId', '', 'destinationResourceType', '',
                'statusCounters', json('{}'), 'resourceData', json('{}'),
                'errors', json('[]'), 'options', json('{}'))
         FROM n`,
    )
    .bind(other)
    .run();
  const capped = await call("GET", "/migrations?total=true", { projectId: other, apiKey: otherKey });
  assert.equal(capped.total, 5000);
  assert.equal(capped.migrations.length, 25);
  passed("total_cap");
  console.log(JSON.stringify({ scenarios }, null, 2));
} finally {
  await runtime.dispose();
}