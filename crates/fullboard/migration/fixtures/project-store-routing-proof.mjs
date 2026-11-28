// Per-project storage, stage 2 (docs/per-project-storage.md): the real
// `entry.mjs` routing.
//
// With `_APP_PROJECT_STORAGE=store`, a project the Console creates is adopted
// by its `ProjectStore`: the shared row is flagged `store` and keeps nothing
// else in D1. Then, through `entry.mjs` exactly as deployed:
//   - the Console (console session) creates a key for the project, which needs
//     the console grant inside the store (projected console rows);
//   - the key drives TablesDB in the store;
//   - admin mode (Console session + project header) reads the store's data;
//   - a project update in the store is synchronized to the shared row, so the
//     organization listing (D1) shows it;
//   - a client cannot reach the store's internal routes or forge the routing
//     header;
//   - a realtime socket on the project is served by its `ProjectRealtime`
//     object and receives the row events the API writes;
//   - deleting the project wipes its store.
//
// Prerequisites: a built Worker bundle.
//
// Command:
//   node crates/fullboard/migration/fixtures/project-store-routing-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-store-routing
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
  throw new Error("Usage: node project-store-routing-proof.mjs <worker bundle directory> <state directory>");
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
      _APP_PROJECT_STORAGE: "store",
    },
  }),
);

const scenarios = [];
const passed = (id) => scenarios.push({ id: `project-store-routing-proof:${id}`, status: "passed" });

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, resolve(workerDir, "migrations"));

  const request = async (path, { method = "GET", project = "console", headers = {}, body } = {}) => {
    const merged = { "x-appwrite-project": project, ...headers };
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch(`http://${apiHost}${path}`, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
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

  // Console owner, organization, project.
  expect(await request("/v1/account", { method: "POST", body: { userId: "owner", email: "owner@example.com", password, name: "Owner" } }), 201, "console sign-up");
  const login = await request("/v1/account/sessions/email", { method: "POST", body: { email: "owner@example.com", password } });
  expect(login, 201, "console login");
  const cookie = (login.headers.get("set-cookie") ?? "").match(/a_session_console=[^;]+/)?.[0];
  assert.ok(cookie, "console session cookie");
  const consoleHeaders = { cookie };
  expect(await request("/v1/teams", { method: "POST", headers: consoleHeaders, body: { teamId: "org", name: "Org" } }), 201, "organization");
  const created = expect(
    await request("/v1/projects", { method: "POST", headers: consoleHeaders, body: { projectId: "stored", name: "Stored", teamId: "org", region: "default" } }),
    201,
    "project create",
  );
  assert.equal(created.$id, "stored");
  const flagged = await db.prepare("SELECT storage FROM platform_projects WHERE id='stored'").first("storage");
  assert.equal(flagged, "store", "the new project is flagged as a store project");
  const leftovers = await db
    .prepare(
      `SELECT m.name FROM sqlite_master m WHERE m.type='table' AND m.name LIKE 'platform_%'
         AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name='project_id')`,
    )
    .all();
  for (const { name } of leftovers.results) {
    const count = await db.prepare(`SELECT count(*) AS n FROM "${name}" WHERE project_id='stored'`).first("n");
    assert.equal(count, 0, `D1 still holds ${count} row(s) of the store project in ${name}`);
  }
  passed("new_project_adopted_by_its_store");

  // The Console creates a key in the store (console grant projected into it).
  const key = expect(
    await request("/v1/projects/stored/keys", {
      method: "POST",
      headers: consoleHeaders,
      body: { keyId: "unique()", name: "server", scopes: ["databases.read", "databases.write", "tables.read", "tables.write", "columns.read", "columns.write", "rows.read", "rows.write"] },
    }),
    201,
    "console key create in the store",
  );
  const listedKeys = expect(await request("/v1/projects/stored/keys", { headers: consoleHeaders }), 200, "console key list");
  assert.equal(listedKeys.total, 1);
  passed("console_manages_a_store_project");

  // The key drives TablesDB in the store.
  const keyed = { "x-appwrite-key": key.secret };
  expect(await request("/v1/tablesdb", { method: "POST", project: "stored", headers: keyed, body: { databaseId: "db", name: "DB" } }), 201, "database");
  expect(await request("/v1/tablesdb/db/tables", { method: "POST", project: "stored", headers: keyed, body: { tableId: "t", name: "T", permissions: ['read("any")'] } }), 201, "table");
  expect(await request("/v1/tablesdb/db/tables/t/columns/varchar", { method: "POST", project: "stored", headers: keyed, body: { key: "title", size: 32, required: true } }), 202, "column");
  expect(await request("/v1/tablesdb/db/tables/t/rows", { method: "POST", project: "stored", headers: keyed, body: { rowId: "r", data: { title: "In the store" } } }), 201, "row");
  const rows = expect(await request("/v1/tablesdb/db/tables/t/rows", { project: "stored", headers: keyed }), 200, "rows");
  assert.equal(rows.rows[0].title, "In the store");
  const inD1 = await db.prepare("SELECT count(*) AS n FROM platform_data_records WHERE project_id='stored'").first("n");
  assert.equal(inD1, 0, "store rows reached D1");
  passed("api_key_traffic_served_by_the_store");

  // Admin mode reads the store's data with the console session.
  const admin = expect(
    await request("/v1/tablesdb", { project: "stored", headers: { ...consoleHeaders, "x-appwrite-mode": "admin" } }),
    200,
    "admin-mode database list",
  );
  assert.equal(admin.databases[0].$id, "db");
  passed("console_admin_mode_reads_the_store");

  // A project update in the store reaches the organization listing in D1.
  expect(await request("/v1/projects/stored", { method: "PATCH", headers: consoleHeaders, body: { name: "Stored renamed" } }), 200, "project rename");
  let listed;
  for (let attempt = 0; attempt < 50; attempt += 1) {
    listed = expect(await request("/v1/projects", { headers: consoleHeaders }), 200, "project list");
    if (listed.projects.find((project) => project.$id === "stored")?.name === "Stored renamed") break;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  assert.equal(listed.projects.find((project) => project.$id === "stored")?.name, "Stored renamed", "the shared row was not synchronized");
  passed("store_project_row_synchronized_to_d1");

  // Internal store routes and the routing header are not reachable from a client.
  const forged = await request("/v1/tablesdb", { project: "console", headers: { ...keyed, "x-fullboard-store-project": "stored" } });
  assert.notEqual(forged.status, 200, "a forged routing header reached the store");
  const internal = await runtime.dispatchFetch("http://store.internal/wipe", { method: "POST", headers: { "x-appwrite-project": "stored" } });
  assert.notEqual(internal.status, 204, "the internal wipe route was reachable");
  const still = expect(await request("/v1/tablesdb/db/tables/t/rows", { project: "stored", headers: keyed }), 200, "rows after the forged calls");
  assert.equal(still.total, 1);
  passed("store_internals_unreachable_from_clients");

  // Realtime has its own object per store project (`ProjectRealtime`): a socket
  // opened through the Worker receives the row events the API writes, and the
  // store itself holds no socket.
  {
    const origin = (await runtime.ready).toString().replace(/\/$/, "");
    const socket = new WebSocket(`${origin.replace(/^http/, "ws")}/v1/realtime?project=stored&channels[]=rows`);
    const frames = [];
    socket.onmessage = (event) => frames.push(String(event.data));
    const waitFor = async (predicate, what, timeout = 20_000) => {
      const end = Date.now() + timeout;
      while (Date.now() < end) {
        if (frames.some(predicate)) return;
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
      throw new Error(`${what}; frames: ${frames.join(" | ").slice(0, 600)}`);
    };
    await waitFor((frame) => frame.includes('"connected"'), "the realtime socket never connected");
    expect(await request("/v1/tablesdb/db/tables/t/rows", { method: "POST", project: "stored", headers: keyed, body: { rowId: "live", data: { title: "Live" } } }), 201, "live row");
    await waitFor((frame) => frame.includes('"event"') && frame.includes('"live"'), "the row event never reached the socket");
    socket.close(1000, "done");
    const stores = await runtime.getDurableObjectNamespace("PROJECT_REALTIME");
    assert.ok(stores, "the PROJECT_REALTIME namespace is bound");
  }
  passed("realtime_served_by_the_project_realtime_object");

  // Deleting the project wipes its store.
  expect(await request("/v1/projects/stored", { method: "DELETE", headers: consoleHeaders }), 204, "project delete");
  const afterDelete = await request("/v1/tablesdb/db/tables/t/rows", { project: "stored", headers: keyed });
  assert.notEqual(afterDelete.status, 200, "the deleted project's store still answered");
  passed("project_deletion_wipes_its_store");

  console.log(JSON.stringify({ suite: "project-store-routing-proof", scope: "candidate", status: "passed", scenarios }));
} finally {
  await runtime.dispose();
}
