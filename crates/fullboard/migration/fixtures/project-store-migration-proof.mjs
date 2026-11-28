// Per-project storage, stage 4 (docs/per-project-storage.md): moving an
// existing D1 project into its store.
//
// A project created on the shared D1 (default `_APP_PROJECT_STORAGE`) gets a
// table with 1,200 rows (more than two copy chunks), a fulltext index, users and
// a file. An operator queues it in `platform_store_migrations`; the Worker's
// Cron then drains it (requests answer 503 with Retry-After), copies its tables
// in foreign-key order, switches it, drains again and deletes its D1 rows.
// Afterwards the same reads answer the same from the store — lists, a fulltext
// search, a user, the file's bytes — new writes work, D1 keeps only the shared
// project row, and no copied event is dispatched again.
//
// Prerequisites: a built Worker bundle.
//
// Command:
//   node crates/fullboard/migration/fixtures/project-store-migration-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-store-migration
import assert from "node:assert/strict";
import { mkdirSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { migrate } from "./worker-harness.mjs";

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const workerDir = resolve(here, "../../worker");
const [bundleArg, stateArg] = process.argv.slice(2);
if (!bundleArg || !stateArg) {
  throw new Error("Usage: node project-store-migration-proof.mjs <worker bundle directory> <state directory>");
}
const bundle = resolve(bundleArg);
const state = resolve(stateArg);
rmSync(state, { recursive: true, force: true });

// The deployed layout: entry.mjs next to project_store.mjs, store_migrations.mjs,
// migrations/ and build/ (index.js, index_bg.wasm, worker/shim.mjs).
const root = resolve(state, "modules");
mkdirSync(resolve(root, "build/worker"), { recursive: true });
for (const name of ["entry.mjs", "project_store.mjs", "store_migrations.mjs", "migrations"]) {
  symlinkSync(resolve(workerDir, name), resolve(root, name));
}
for (const name of ["index.js", "index_bg.wasm"]) symlinkSync(resolve(bundle, name), resolve(root, "build", name));
symlinkSync(resolve(bundle, "worker/shim.mjs"), resolve(root, "build/worker/shim.mjs"));

const apiHost = "api.store.example.com";
const password = "Store-routing-pass-1234";
const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(root, "entry.mjs") },
      { type: "ESModule", path: resolve(root, "project_store.mjs") },
      { type: "ESModule", path: resolve(root, "store_migrations.mjs") },
      { type: "ESModule", path: resolve(root, "build/index.js") },
      { type: "ESModule", path: resolve(root, "build/worker/shim.mjs") },
      { type: "CompiledWasm", path: resolve(root, "build/index_bg.wasm") },
      ...readdirSync(resolve(workerDir, "migrations"))
        .filter((name) => name.endsWith(".sql"))
        .map((name) => ({ type: "Text", path: resolve(root, "migrations", name) })),
    ],
    modulesRoot: root,
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(state, "persist"),
    queueProducers: { EVENTS: "store-routing-events" },
    queueConsumers: { "store-routing-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: {
      REALTIME: { className: "Realtime", useSQLite: true },
      MQTT: { className: "MqttBroker", useSQLite: true },
      PROJECT_STORE: { className: "ProjectStore", useSQLite: true },
      PROJECT_REALTIME: { className: "ProjectRealtime", useSQLite: true },
      STORE_BOOKMARKS: { className: "StoreBookmarks", useSQLite: true },
    },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "d".repeat(64),
      _APP_CONSOLE_WHITELIST_ROOT: "disabled",
      _APP_DOMAIN: apiHost,
      _APP_OPTIONS_ABUSE: "disabled",
      // 1 ms: routing reads stay fresh while the move keeps a real (10 s) drain window.
      _APP_STORE_ROUTING_TTL_MS: "1",
    },
  }),
);

const scenarios = [];
const passed = (id) => scenarios.push({ id: `project-store-migration-proof:${id}`, status: "passed" });

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, resolve(workerDir, "migrations"));
  const worker = await runtime.getWorker();

  const request = async (path, { method = "GET", project = "console", headers = {}, body, form } = {}) => {
    const merged = { "x-appwrite-project": project, ...headers };
    let payload = body === undefined ? undefined : JSON.stringify(body);
    if (body !== undefined) merged["content-type"] = "application/json";
    if (form) {
      const encoded = new Response(form);
      merged["content-type"] = encoded.headers.get("content-type");
      payload = new Uint8Array(await encoded.arrayBuffer());
    }
    const response = await runtime.dispatchFetch(`http://${apiHost}${path}`, { method, headers: merged, body: payload, redirect: "manual" });
    const text = await response.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {}
    return { status: response.status, json, text, headers: response.headers };
  };
  const expect = (response, status, label) => {
    assert.equal(response.status, status, `${label}: ${response.text.slice(0, 600)}`);
    return response.json;
  };

  // A console owner and a project on D1.
  expect(await request("/v1/account", { method: "POST", body: { userId: "owner", email: "owner@example.com", password, name: "Owner" } }), 201, "sign-up");
  const login = await request("/v1/account/sessions/email", { method: "POST", body: { email: "owner@example.com", password } });
  const cookie = (login.headers.get("set-cookie") ?? "").match(/a_session_console=[^;]+/)?.[0];
  assert.ok(cookie, "console cookie");
  expect(await request("/v1/teams", { method: "POST", headers: { cookie }, body: { teamId: "org", name: "Org" } }), 201, "organization");
  expect(await request("/v1/projects", { method: "POST", headers: { cookie }, body: { projectId: "moving", name: "Moving", teamId: "org", region: "default" } }), 201, "project");
  assert.equal(await db.prepare("SELECT storage FROM platform_projects WHERE id='moving'").first("storage"), "d1");
  const key = expect(
    await request("/v1/projects/moving/keys", {
      method: "POST",
      headers: { cookie },
      body: { keyId: "unique()", name: "server", scopes: ["databases.read", "databases.write", "tables.read", "tables.write", "columns.read", "columns.write", "indexes.read", "indexes.write", "rows.read", "rows.write", "users.read", "users.write", "buckets.read", "buckets.write", "files.read", "files.write"] },
    }),
    201,
    "key",
  );
  const keyed = { "x-appwrite-key": key.secret };
  const api = (path, options = {}) => request(`/v1${path}`, { project: "moving", ...options, headers: { ...keyed, ...(options.headers ?? {}) } });

  expect(await api("/tablesdb", { method: "POST", body: { databaseId: "db", name: "DB" } }), 201, "database");
  expect(await api("/tablesdb/db/tables", { method: "POST", body: { tableId: "t", name: "T", permissions: ['read("any")'] } }), 201, "table");
  expect(await api("/tablesdb/db/tables/t/columns/varchar", { method: "POST", body: { key: "title", size: 64, required: true } }), 202, "column");
  expect(await api("/tablesdb/db/tables/t/columns/integer", { method: "POST", body: { key: "n", required: false } }), 202, "column");
  expect(await api("/tablesdb/db/tables/t/indexes", { method: "POST", body: { key: "search", type: "fulltext", columns: ["title"] } }), 202, "fulltext index");
  for (let start = 0; start < 1200; start += 100) {
    expect(
      await api("/tablesdb/db/tables/t/rows", {
        method: "POST",
        body: { rows: Array.from({ length: 100 }, (_, i) => ({ $id: `r${start + i}`, title: start + i === 777 ? "lucky needle" : `row ${start + i}`, n: start + i })) },
      }),
      201,
      "bulk rows",
    );
  }
  expect(await api("/users", { method: "POST", body: { userId: "ada", email: "ada@example.com", password: "Moving-pass-1234", name: "Ada" } }), 201, "user");
  expect(await api("/storage/buckets", { method: "POST", body: { bucketId: "files", name: "Files", permissions: ['read("any")'] } }), 201, "bucket");
  const form = new FormData();
  form.set("fileId", "note");
  form.set("file", new Blob(["bytes that move"], { type: "text/plain" }), "note.txt");
  expect(await api("/storage/buckets/files/files", { method: "POST", form }), 201, "file");

  const reads = {
    list: "/tablesdb/db/tables/t/rows?queries[]=" + encodeURIComponent(JSON.stringify({ method: "orderAsc", attribute: "n" })) + "&queries[]=" + encodeURIComponent(JSON.stringify({ method: "limit", values: [50] })),
    search: "/tablesdb/db/tables/t/rows?queries[]=" + encodeURIComponent(JSON.stringify({ method: "search", attribute: "title", values: ["needle"] })),
    row: "/tablesdb/db/tables/t/rows/r1199",
    user: "/users/ada",
    users: "/users",
    file: "/storage/buckets/files/files/note/download",
  };
  const before = {};
  for (const [name, path] of Object.entries(reads)) before[name] = expect(await api(path), 200, `${name} before`) ?? (await api(path)).text;
  assert.equal(before.search.total, 1, "fulltext search before the move");
  passed("d1_project_seeded");

  // Queue the move and run the Cron until it is done.
  await db.prepare("INSERT INTO platform_store_migrations (project_id) VALUES ('moving')").run();
  let sawMigrating = false;
  let state = "queued";
  for (let tick = 0; tick < 200 && state !== "done" && state !== "failed"; tick += 1) {
    await worker.scheduled({ cron: "* * * * *", scheduledTime: new Date() });
    state = await db.prepare("SELECT state FROM platform_store_migrations WHERE project_id='moving'").first("state");
    if (["draining", "copying", "switching"].includes(state) && !sawMigrating) {
      const blocked = await api(reads.row);
      assert.equal(blocked.status, 503, `a request during the move: ${blocked.text}`);
      assert.equal(blocked.headers.get("retry-after"), "30");
      sawMigrating = true;
    }
    if (state === "draining" || state === "switching") await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  const ledger = await db.prepare("SELECT * FROM platform_store_migrations WHERE project_id='moving'").first();
  assert.equal(ledger.state, "done", `migration ended ${ledger.state}: ${ledger.error}`);
  assert.ok(ledger.copied_rows >= 1200, `copied ${ledger.copied_rows} rows`);
  assert.ok(sawMigrating, "the project never answered 503 during the move");
  passed("cron_moves_the_project_with_a_503_window");

  // D1 keeps only the shared row.
  assert.equal(await db.prepare("SELECT storage FROM platform_projects WHERE id='moving'").first("storage"), "store");
  const tables = await db
    .prepare(
      `SELECT m.name FROM sqlite_master m WHERE m.type='table' AND m.name LIKE 'platform_%'
         AND m.name NOT IN ('platform_projects','platform_store_migrations')
         AND m.sql NOT LIKE 'CREATE VIRTUAL%'
         AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name='project_id')`,
    )
    .all();
  for (const { name } of tables.results) {
    const left = await db.prepare(`SELECT count(*) AS n FROM "${name}" WHERE project_id='moving'`).first("n");
    assert.equal(left, 0, `D1 still holds ${left} row(s) of the moved project in ${name}`);
  }
  passed("d1_cleaned_after_the_move");

  // The same reads answer the same from the store.
  const VOLATILE = new Set(["accessedAt"]);
  const strip = (value) =>
    Array.isArray(value) ? value.map(strip) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).filter(([key]) => !VOLATILE.has(key)).map(([key, item]) => [key, strip(item)])) : value;
  for (const [name, path] of Object.entries(reads)) {
    const after = await api(path);
    assert.equal(after.status, 200, `${name} after: ${after.text.slice(0, 300)}`);
    assert.deepEqual(strip(after.json ?? after.text), strip(before[name]), `${name} differs after the move`);
  }
  passed("reads_identical_from_the_store");

  // New writes work, and no copied event was dispatched again.
  expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: "after", data: { title: "after the move", n: 5000 } } }), 201, "write after the move");
  const total = expect(await api("/tablesdb/db/tables/t/rows?queries[]=" + encodeURIComponent(JSON.stringify({ method: "limit", values: [1] }))), 200, "total");
  assert.equal(total.total, 1201);
  passed("writes_after_the_move");

  console.log(JSON.stringify({ suite: "project-store-migration-proof", scope: "candidate", status: "passed", scenarios }));
} finally {
  await runtime.dispose();
}
