// Per-project storage, stage 1 (docs/per-project-storage.md).
//
// Proves that the unchanged Rust handlers run inside a `ProjectStore` Durable
// Object whose `PLATFORM` binding is the D1-shaped facade over the object's own
// SQLite (`worker/project_store.mjs`): the same API scenario — TablesDB
// database, table, columns, index, rows (single and bulk), queries, get,
// update, upsert, delete, a transaction, users, a bucket with a file — is played
// against a project stored in the shared D1 and against a project stored in its
// own object, and every status and body must match once ids and timestamps are
// normalized. A realtime socket on the store project receives its row events,
// the store's outbox is dispatched by its own queue, and isolation holds: the
// store project leaves no row in D1, and the D1 project none in the store.
//
// Prerequisites: a built Worker bundle (`worker-build ... --out-dir <bundle>`).
//
// Command:
//   node crates/fullboard/migration/fixtures/project-store-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-store
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { migrate, sha256 } from "./worker-harness.mjs";

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const workerDir = resolve(here, "../../worker");
const [bundleArg, stateArg] = process.argv.slice(2);
if (!bundleArg || !stateArg) {
  throw new Error("Usage: node project-store-proof.mjs <worker bundle directory> <state directory>");
}
const bundle = resolve(bundleArg);
const state = resolve(stateArg);
rmSync(state, { recursive: true, force: true });
const root = resolve(state, "modules");
mkdirSync(root, { recursive: true });
for (const name of ["index.js", "index_bg.wasm"]) symlinkSync(resolve(bundle, name), resolve(root, name));
symlinkSync(resolve(workerDir, "project_store.mjs"), resolve(root, "project_store.mjs"));

// The proof's entry: a project listed in STORE_PROJECTS is served by its
// object; every other request runs on the shared D1. `/__store/sql` exists only
// here, to seed and inspect a store.
writeFileSync(
  resolve(root, "entry.mjs"),
  `import RustWorker, { MqttBroker, Realtime } from "./index.js";
import { projectStoreClass } from "./project_store.mjs";
export { MqttBroker, Realtime };
const Base = projectStoreClass(RustWorker, (env) => JSON.parse(env.STORE_MIGRATIONS), Realtime);
export class ProjectStore extends Base {
  async fetch(request) {
    if (new URL(request.url).pathname === "/__store/cron") {
      this.lastCron = 0;
      await this.cron();
      return new Response(null, { status: 204 });
    }
    if (new URL(request.url).pathname === "/__store/sql") {
      const { sql, params } = await request.json();
      return Response.json(this.storage.sql.exec(sql, ...(params ?? [])).toArray());
    }
    return super.fetch(request);
  }
}
export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const project = request.headers.get("x-appwrite-project") ?? url.searchParams.get("project");
    if (project && env.STORE_PROJECTS.split(",").includes(project)) {
      return env.PROJECT_STORE.get(env.PROJECT_STORE.idFromName(project)).fetch(request);
    }
    return RustWorker.prototype.fetch.call({ env, ctx }, request);
  },
};
`,
);

const migrationsDir = resolve(workerDir, "migrations");
const migrations = readdirSync(migrationsDir)
  .filter((name) => name.endsWith(".sql"))
  .sort()
  .map((name) => ({ name, sql: readFileSync(resolve(migrationsDir, name), "utf8") }));

const secret = "c".repeat(64);
const runtime = new Miniflare(convertV4MiniflareOptions({
  host: "127.0.0.1",
  port: 0,
  modules: [
    { type: "ESModule", path: resolve(root, "entry.mjs") },
    { type: "ESModule", path: resolve(root, "index.js") },
    { type: "ESModule", path: resolve(root, "project_store.mjs") },
    { type: "CompiledWasm", path: resolve(root, "index_bg.wasm") },
  ],
  modulesRoot: root,
  compatibilityDate: "2026-11-19",
  d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
  resourcePersistencePath: resolve(state, "persist"),
  durableObjects: {
    PROJECT_STORE: { className: "ProjectStore", useSQLite: true },
    REALTIME: { className: "Realtime", useSQLite: true },
    MQTT: { className: "MqttBroker", useSQLite: true },
  },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
  bindings: {
    APP_LOCALE: "en",
    APP_STORAGE_ANTIVIRUS: "disabled",
    APP_STORAGE_SIGNATURE: "local",
    _APP_OPENSSL_KEY_V1: secret,
    _APP_OPTIONS_ABUSE: "disabled",
    STORE_PROJECTS: "store-p",
    STORE_MIGRATIONS: JSON.stringify(migrations),
  },
}));

const scenarios = [];
const passed = (id) => scenarios.push({ id: `project-store-proof:${id}`, status: "passed" });

try {
  const origin = (await runtime.ready).toString().replace(/\/$/, "");
  const d1 = await runtime.getD1Database("PLATFORM");
  await migrate(d1, migrationsDir);

  const keySecret = "standard_project_store_proof_key";
  const digest = sha256(keySecret);
  const scopes = JSON.stringify([
    "databases.read", "databases.write", "tables.read", "tables.write", "columns.read", "columns.write",
    "indexes.read", "indexes.write", "rows.read", "rows.write", "users.read", "users.write",
    "buckets.read", "buckets.write", "files.read", "files.write", "project.read", "project.write", "rules.read", "rules.write",
  ]);
  const projectRow = "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?1,1,1,1,1,'{}','{}','{}')";
  const keyRow = "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?1,?2,?3,NULL,'proof-key','{}',0)";

  // The shared project lives in D1 only.
  await d1.prepare(projectRow).bind("shared-p").run();
  await d1.prepare(keyRow).bind("shared-p", digest, scopes).run();
  // The store project lives in its object only.
  const storeSql = async (sql, params = []) => {
    const response = await runtime.dispatchFetch(`${origin}/__store/sql?project=store-p`, {
      method: "POST",
      headers: { "x-appwrite-project": "store-p", "content-type": "application/json" },
      body: JSON.stringify({ sql, params }),
    });
    assert.equal(response.status, 200, await response.clone().text());
    return response.json();
  };
  await storeSql(projectRow, ["store-p"]);
  await storeSql(keyRow, ["store-p", digest, scopes]);
  passed("store_schema_applied_from_the_d1_migrations");

  const call = async (project, method, path, body, form) => {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": keySecret };
    if (body !== undefined) headers["content-type"] = "application/json";
    if (form) {
      // Miniflare's fetch takes its own undici types; send the encoded multipart bytes.
      const encoded = new Response(form);
      headers["content-type"] = encoded.headers.get("content-type");
      form = new Uint8Array(await encoded.arrayBuffer());
    }
    const response = await runtime.dispatchFetch(`${origin}/v1${path}`, {
      method,
      headers,
      body: form ?? (body === undefined ? undefined : JSON.stringify(body)),
    });
    const text = await response.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {}
    return { status: response.status, json, text };
  };

  const VOLATILE = new Set(["$createdAt", "$updatedAt", "expire", "accessedAt", "registration", "passwordUpdate", "time", "$sequence", "signature"]);
  const normalize = (value, project) => {
    if (Array.isArray(value)) return value.map((item) => normalize(item, project));
    if (value && typeof value === "object") {
      return Object.fromEntries(
        Object.entries(value)
          .filter(([key]) => !VOLATILE.has(key))
          .map(([key, item]) => [key, normalize(item, project)]),
      );
    }
    if (typeof value !== "string") return value;
    // Generated ids (`ID::unique()`, 20 hex characters) and salted hashes differ per call.
    if (/^[0-9a-f]{20}$/.test(value)) return "<unique>";
    if (value.startsWith("$argon2")) return "<argon2>";
    return value.replaceAll(project, "<project>");
  };

  const steps = [
    ["database create", "POST", "/tablesdb", { databaseId: "db", name: "Store DB" }],
    ["table create", "POST", "/tablesdb/db/tables", { tableId: "items", name: "Items", permissions: ['read("any")'], rowSecurity: false }],
    ["varchar column", "POST", "/tablesdb/db/tables/items/columns/varchar", { key: "title", size: 64, required: true }],
    ["integer column", "POST", "/tablesdb/db/tables/items/columns/integer", { key: "qty", required: false }],
    ["email column", "POST", "/tablesdb/db/tables/items/columns/email", { key: "owner", required: false }],
    ["boolean column", "POST", "/tablesdb/db/tables/items/columns/boolean", { key: "done", required: false, default: false }],
    ["columns list", "GET", "/tablesdb/db/tables/items/columns"],
    ["index create", "POST", "/tablesdb/db/tables/items/indexes", { key: "by_qty", type: "key", columns: ["qty"], orders: ["ASC"] }],
    ["row create 1", "POST", "/tablesdb/db/tables/items/rows", { rowId: "r1", data: { title: "One", qty: 1, owner: "a@example.com" } }],
    ["row create 2", "POST", "/tablesdb/db/tables/items/rows", { rowId: "r2", data: { title: "Two", qty: 2, done: true } }],
    ["rows bulk", "POST", "/tablesdb/db/tables/items/rows", { rows: [3, 4, 5, 6].map((n) => ({ $id: `r${n}`, title: `Row ${n}`, qty: n * 10 })) }],
    ["row invalid email", "POST", "/tablesdb/db/tables/items/rows", { rowId: "bad", data: { title: "Bad", owner: "not-an-email" } }],
    ["row duplicate", "POST", "/tablesdb/db/tables/items/rows", { rowId: "r1", data: { title: "Dup" } }],
    ["rows list", "GET", "/tablesdb/db/tables/items/rows"],
    ["rows query", "GET", `/tablesdb/db/tables/items/rows?queries[]=${encodeURIComponent(JSON.stringify({ method: "greaterThan", attribute: "qty", values: [5] }))}&queries[]=${encodeURIComponent(JSON.stringify({ method: "orderDesc", attribute: "qty" }))}`],
    ["row get", "GET", "/tablesdb/db/tables/items/rows/r2"],
    ["row update", "PATCH", "/tablesdb/db/tables/items/rows/r2", { data: { title: "Two updated" } }],
    ["row upsert", "PUT", "/tablesdb/db/tables/items/rows/r9", { data: { title: "Nine", qty: 9 } }],
    ["row delete", "DELETE", "/tablesdb/db/tables/items/rows/r1"],
    ["row missing", "GET", "/tablesdb/db/tables/items/rows/r1"],
    ["user create", "POST", "/users", { userId: "ada", email: "ada@example.com", password: "Store-proof-pass", name: "Ada" }],
    ["users list", "GET", "/users"],
    ["bucket create", "POST", "/storage/buckets", { bucketId: "files", name: "Files", fileSecurity: false, permissions: ['read("any")'] }],
    ["variable create", "POST", "/project/variables", { variableId: "v1", key: "GREETING", value: "hi" }],
    ["variables list", "GET", "/project/variables"],
    ["proxy rules list", "GET", "/proxy/rules"],
  ];

  const expectedStatus = { "variable create": 201, "variables list": 200, "proxy rules list": 200 };
  for (const [label, method, path, body] of steps) {
    const shared = await call("shared-p", method, path, body);
    const stored = await call("store-p", method, path, body);
    if (expectedStatus[label]) {
      assert.equal(shared.status, expectedStatus[label], `${label} on D1: ${shared.text.slice(0, 300)}`);
      assert.equal(stored.status, expectedStatus[label], `${label} in the store: ${stored.text.slice(0, 300)}`);
    }
    assert.equal(stored.status, shared.status, `${label}: status ${stored.status} in the store, ${shared.status} in D1: ${stored.text.slice(0, 400)}`);
    assert.deepEqual(normalize(stored.json, "store-p"), normalize(shared.json, "shared-p"), `${label}: bodies differ`);
  }
  passed("tablesdb_users_and_buckets_answer_the_same_from_a_store");

  // A transaction commits inside the store like on D1.
  for (const project of ["shared-p", "store-p"]) {
    const transaction = await call(project, "POST", "/tablesdb/transactions", { ttl: 60 });
    assert.equal(transaction.status, 201, transaction.text);
    const staged = await call(project, "POST", `/tablesdb/transactions/${transaction.json.$id}/operations`, {
      operations: [{ action: "create", databaseId: "db", tableId: "items", rowId: "tx", data: { title: "From tx", qty: 7 } }],
    });
    assert.equal(staged.status, 201, staged.text);
    const committed = await call(project, "PATCH", `/tablesdb/transactions/${transaction.json.$id}`, { commit: true });
    assert.equal(committed.status, 200, committed.text);
    const row = await call(project, "GET", "/tablesdb/db/tables/items/rows/tx");
    assert.equal(row.json?.title, "From tx", `${project}: ${row.text}`);
  }
  passed("transactions_commit_in_a_store");

  // A file round-trips; R2 keys are project-namespaced, so the bucket is shared.
  for (const project of ["shared-p", "store-p"]) {
    const form = new FormData();
    form.set("fileId", "note");
    form.set("file", new Blob(["store proof bytes"], { type: "text/plain" }), "note.txt");
    const upload = await call(project, "POST", "/storage/buckets/files/files", undefined, form);
    assert.equal(upload.status, 201, upload.text);
    const download = await call(project, "GET", "/storage/buckets/files/files/note/download");
    assert.equal(download.text, "store proof bytes", `${project}: ${download.status}`);
  }
  passed("files_round_trip_from_a_store");

  // Realtime: a socket on the store project receives the row events its API
  // writes, through the store's own Realtime instance and outbox.
  {
    const url = `${origin.replace(/^http/, "ws")}/v1/realtime?project=store-p&channels[]=rows`;
    const socket = new WebSocket(url);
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
    await waitFor((frame) => frame.includes('"connected"'), "the store socket never connected");
    const created = await call("store-p", "POST", "/tablesdb/db/tables/items/rows", { rowId: "live", data: { title: "Live", qty: 42 } });
    assert.equal(created.status, 201, created.text);
    await waitFor((frame) => frame.includes('"event"') && frame.includes('"live"'), "the row event never reached the store socket");
    socket.close(1000, "done");
  }
  passed("realtime_events_flow_from_a_store");

  // The store's outbox is dispatched by its own queue, not the shared consumer.
  {
    const end = Date.now() + 20_000;
    let pending;
    do {
      pending = (await storeSql("SELECT count(*) AS n FROM platform_outbox WHERE dispatched_at IS NULL"))[0].n;
      if (pending === 0) break;
      await new Promise((resolve) => setTimeout(resolve, 200));
    } while (Date.now() < end);
    assert.equal(pending, 0, "store outbox rows were left undispatched");
    const logged = (await storeSql("SELECT count(*) AS n FROM platform_event_log"))[0].n;
    assert.ok(logged > 0, "the store logged no dispatched event");
  }
  passed("store_outbox_dispatched_by_its_own_queue");

  // The store runs the Cron matrix on its own data: an expired list-cache entry
  // of the store project is pruned by the store's scheduled run.
  {
    const cached = await call("store-p", "GET", "/tablesdb/db/tables/items/rows?ttl=1");
    assert.equal(cached.status, 200, cached.text);
    const entries = (await storeSql("SELECT count(*) AS n FROM platform_list_cache"))[0].n;
    assert.ok(entries > 0, "the list read did not populate the store's cache");
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const cron = await runtime.dispatchFetch(`${origin}/__store/cron?project=store-p`, { method: "POST", headers: { "x-appwrite-project": "store-p" } });
    assert.equal(cron.status, 204, await cron.text());
    const left = (await storeSql("SELECT count(*) AS n FROM platform_list_cache"))[0].n;
    assert.equal(left, 0, "the store's Cron run left expired cache entries");
  }
  passed("store_runs_the_cron_matrix_on_its_data");

  // Isolation: nothing of the store project reaches D1, and the reverse.
  const inD1 = await d1.prepare("SELECT count(*) AS n FROM platform_data_records WHERE project_id='store-p'").first("n");
  assert.equal(inD1, 0, "store rows leaked into D1");
  const projectInD1 = await d1.prepare("SELECT count(*) AS n FROM platform_projects WHERE id='store-p'").first("n");
  assert.equal(projectInD1, 0);
  const sharedInStore = await storeSql("SELECT count(*) AS n FROM platform_data_records WHERE project_id='shared-p'");
  assert.equal(sharedInStore[0].n, 0, "D1 rows reached the store");
  const storeRows = await storeSql("SELECT count(*) AS n FROM platform_data_records WHERE project_id='store-p'");
  assert.equal(storeRows[0].n, 8, "the store keeps its rows");
  passed("store_and_d1_are_isolated");

  console.log(JSON.stringify({ suite: "project-store-proof", scope: "candidate", status: "passed", scenarios }));
} finally {
  await runtime.dispose();
}

