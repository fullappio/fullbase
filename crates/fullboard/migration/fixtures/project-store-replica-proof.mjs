// Per-project storage, read replicas (docs/per-project-storage.md §7).
//
// With `_APP_STORE_READ_REPLICAS=2`, the read statements of a store project's
// GET requests run on one of two replica objects that follow the primary by
// row shipment; a read names the log position its isolate's writes reached,
// and a replica behind it waits or pulls. Through the real `entry.mjs`:
//   - every write is visible to the very next read (20 write-then-read rounds),
//     including updates and deletes;
//   - a fulltext search and a list-cache GET (whose cache write goes to the
//     primary) answer correctly from a replica;
//   - both replicas hold exactly the primary's rows, so they did serve and
//     follow the project;
//   - the event pipeline's tables (outbox, delivery log, …) stay on the
//     primary: no replica holds one of their rows;
//   - with replicas slower than their read lease (fault injection), a read
//     sent straight to a replica, as from another isolate, still sees every
//     write that has answered;
//   - the replica count follows the read load (`_APP_STORE_REPLICAS_MIN`,
//     `_APP_STORE_REPLICA_TARGET_RPS`): a read burst adds a replica, idleness
//     retires it, and a retired replica refuses reads;
//   - under session consistency, writes do not wait for slow replicas and a
//     client's next reads see its own writes (its bookmark), including a
//     client that just signed in, with its new session.
//
// Prerequisites: a built Worker bundle.
//
// Command:
//   node crates/fullboard/migration/fixtures/project-store-replica-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-store-replica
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
  throw new Error("Usage: node project-store-replica-proof.mjs <worker bundle directory> <state directory>");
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
const options = {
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
    _APP_STORE_READ_REPLICAS: "2",
  },
};
const runtime = new Miniflare(convertV4MiniflareOptions(options));

const scenarios = [];
const passed = (id) => scenarios.push({ id: `project-store-replica-proof:${id}`, status: "passed" });

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, resolve(workerDir, "migrations"));
  const request = async (path, { method = "GET", project = "console", headers = {}, body } = {}) => {
    const merged = { "x-appwrite-project": project, ...headers };
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch(`http://${apiHost}${path}`, { method, headers: merged, body: body === undefined ? undefined : JSON.stringify(body), redirect: "manual" });
    const text = await response.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {}
    return { status: response.status, json, text, headers: response.headers };
  };
  const expect = (response, status, label) => {
    assert.equal(response.status, status, `${label}: ${response.text.slice(0, 500)}`);
    return response.json;
  };
  expect(await request("/v1/account", { method: "POST", body: { userId: "owner", email: "owner@example.com", password, name: "Owner" } }), 201, "sign-up");
  const login = await request("/v1/account/sessions/email", { method: "POST", body: { email: "owner@example.com", password } });
  const cookie = (login.headers.get("set-cookie") ?? "").match(/a_session_console=[^;]+/)?.[0];
  expect(await request("/v1/teams", { method: "POST", headers: { cookie }, body: { teamId: "org", name: "Org" } }), 201, "organization");
  expect(await request("/v1/projects", { method: "POST", headers: { cookie }, body: { projectId: "replicated", name: "Replicated", teamId: "org", region: "default" } }), 201, "project");
  const key = expect(
    await request("/v1/projects/replicated/keys", {
      method: "POST",
      headers: { cookie },
      body: { keyId: "unique()", name: "server", scopes: ["databases.read", "databases.write", "tables.read", "tables.write", "columns.read", "columns.write", "indexes.read", "indexes.write", "rows.read", "rows.write", "users.read", "users.write"] },
    }),
    201,
    "key",
  );
  const api = (path, options = {}) => request(`/v1${path}`, { project: "replicated", ...options, headers: { "x-appwrite-key": key.secret, ...(options.headers ?? {}) } });
  expect(await api("/tablesdb", { method: "POST", body: { databaseId: "db", name: "DB" } }), 201, "database");
  expect(await api("/tablesdb/db/tables", { method: "POST", body: { tableId: "t", name: "T", permissions: ['read("any")'] } }), 201, "table");
  expect(await api("/tablesdb/db/tables/t/columns/varchar", { method: "POST", body: { key: "title", size: 64, required: true } }), 202, "column");
  expect(await api("/tablesdb/db/tables/t/columns/integer", { method: "POST", body: { key: "n", required: false } }), 202, "column");
  expect(await api("/tablesdb/db/tables/t/indexes", { method: "POST", body: { key: "search", type: "fulltext", columns: ["title"] } }), 202, "fulltext");
  passed("schema_through_the_primary");

  for (let i = 0; i < 20; i += 1) {
    expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: `r${i}`, data: { title: `row number ${i}`, n: i } } }), 201, `write ${i}`);
    const read = expect(await api(`/tablesdb/db/tables/t/rows/r${i}`), 200, `read after write ${i}`);
    assert.equal(read.n, i);
    const list = expect(await api("/tablesdb/db/tables/t/rows"), 200, `list after write ${i}`);
    assert.equal(list.total, i + 1, `list ${i} saw ${list.total} rows`);
  }
  passed("every_write_visible_to_the_next_read");

  expect(await api("/tablesdb/db/tables/t/rows/r3", { method: "PATCH", body: { data: { title: "updated needle" } } }), 200, "update");
  assert.equal(expect(await api("/tablesdb/db/tables/t/rows/r3"), 200, "read update").title, "updated needle");
  expect(await api("/tablesdb/db/tables/t/rows/r4", { method: "DELETE" }), 204, "delete");
  expect(await api("/tablesdb/db/tables/t/rows/r4"), 404, "read after delete");
  passed("updates_and_deletes_visible_at_once");

  const search = expect(await api("/tablesdb/db/tables/t/rows?queries[]=" + encodeURIComponent(JSON.stringify({ method: "search", attribute: "title", values: ["needle"] }))), 200, "search");
  assert.equal(search.total, 1);
  assert.equal(search.rows[0].$id, "r3");
  const first = await api("/tablesdb/db/tables/t/rows?ttl=60");
  const second = await api("/tablesdb/db/tables/t/rows?ttl=60");
  assert.equal(first.status, 200);
  assert.equal(second.headers.get("x-appwrite-cache"), "hit", "the cached list was not served");
  passed("search_and_list_cache_from_replicas");

  // Background work (the store's queue applies a column delete) reaches the replicas.
  expect(await api("/tablesdb/db/tables/t/columns/n", { method: "DELETE" }), 204, "column delete");
  let gone = false;
  for (let attempt = 0; attempt < 100 && !gone; attempt += 1) {
    const columns = expect(await api("/tablesdb/db/tables/t/columns"), 200, "columns");
    gone = !columns.columns.some((column) => column.key === "n");
    if (!gone) await new Promise((resolve) => setTimeout(resolve, 200));
  }
  assert.ok(gone, "the queued column delete never reached the replicas");
  passed("background_writes_reach_the_replicas");

  // Both replicas mirror the primary exactly.
  const namespace = await runtime.getDurableObjectNamespace("PROJECT_STORE");
  const count = (stub, method) =>
    method === "read"
      ? stub.readSql("replicated", [{ query: "SELECT count(*) AS n, group_concat(id) AS ids FROM (SELECT id FROM platform_data_records ORDER BY id)", params: [] }])
      : stub.runSql("replicated", [{ query: "SELECT count(*) AS n, group_concat(id) AS ids FROM (SELECT id FROM platform_data_records ORDER BY id)", params: [] }], false);
  const primary = (await count(namespace.get(namespace.idFromName("replicated")), "write"))[0].results[0];
  for (const index of [0, 1]) {
    const replica = (await count(namespace.get(namespace.idFromName(`replicated#r${index}`)), "read"))[0].results[0];
    assert.deepEqual(replica, primary, `replica ${index} differs from the primary`);
  }
  assert.equal(primary.n, 19);
  // A replica's tables carry no foreign keys: its first copy runs page by page
  // while the primary keeps writing, so a child can arrive before its parent.
  const schema = await namespace.get(namespace.idFromName("replicated#r0")).readSql("replicated", [
    { query: "SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND sql LIKE '%REFERENCES%'", params: [] },
  ]);
  assert.equal(schema[0].results[0].n, 0, "a replica table still declares a foreign key");
  passed("replicas_mirror_the_primary");

  // The event pipeline's tables stay on the primary: every write above logged
  // outbox rows there, and no replica holds or receives one.
  const outbox = { query: "SELECT count(*) AS n FROM platform_outbox WHERE project_id = 'replicated'", params: [] };
  const primaryOutbox = (await namespace.get(namespace.idFromName("replicated")).runSql("replicated", [outbox], false))[0].results[0].n;
  assert.ok(primaryOutbox >= 20, `the primary logged ${primaryOutbox} outbox rows`);
  for (const index of [0, 1]) {
    const mirrored = (await namespace.get(namespace.idFromName(`replicated#r${index}`)).readSql("replicated", [outbox]))[0].results[0].n;
    assert.equal(mirrored, 0, `replica ${index} holds ${mirrored} outbox rows`);
  }
  passed("event_pipeline_tables_stay_on_the_primary");

  // Reads from any isolate see every write that has answered, even through a
  // replica slower than a lease: here every replica applies a shipment 600 ms
  // late (fault injection), past its 250 ms lease. A write then answers once
  // the replicas' leases ended, and a replica without a lease renews it from
  // the primary before it reads. The reads go straight to each replica with
  // no log position, as from an isolate that never saw the write.
  await runtime.setOptions(convertV4MiniflareOptions({ ...options, bindings: { ...options.bindings, _APP_STORE_FAULT_APPLY_DELAY_MS: "600" } }));
  const slowNamespace = await runtime.getDurableObjectNamespace("PROJECT_STORE");
  const rowCount = { query: "SELECT count(*) AS n FROM platform_data_records WHERE project_id = 'replicated' AND id LIKE 'slow%'", params: [] };
  for (let i = 0; i < 5; i += 1) {
    const started = Date.now();
    expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: `slow${i}`, data: { title: `slow ${i}` } } }), 201, `slow write ${i}`);
    const took = Date.now() - started;
    assert.ok(took < 3_000, `a write waited ${took} ms for replicas slower than a lease`);
    for (const index of [0, 1]) {
      const seen = (await slowNamespace.get(slowNamespace.idFromName(`replicated#r${index}`)).readSql("replicated", [rowCount], 0, index))[0].results[0].n;
      assert.equal(seen, i + 1, `replica ${index} answered ${seen} of ${i + 1} answered writes`);
    }
  }
  passed("reads_from_any_isolate_see_every_answered_write");

  // The replica count follows the read load: with at most two replicas, at
  // least one, and five reads a second per replica, a burst of reads brings
  // the second replica in (after its first copy), and once reads stop the
  // count goes back to one. A read that lands on the retired replica is
  // refused there and served by an active one.
  await runtime.setOptions(
    convertV4MiniflareOptions({
      ...options,
      bindings: { ...options.bindings, _APP_STORE_REPLICAS_MIN: "1", _APP_STORE_REPLICA_TARGET_RPS: "5", _APP_STORE_SCALE_DOWN_AFTER_MS: "2000" },
    }),
  );
  const scaled = await runtime.getDurableObjectNamespace("PROJECT_STORE");
  const primaryStore = () => scaled.get(scaled.idFromName("replicated"));
  const activeNow = async () => (await primaryStore().runSql("replicated", [{ query: "SELECT 1", params: [] }], false, true)).replicas;
  let peak = await activeNow();
  const burstEnd = Date.now() + 14_000;
  while (Date.now() < burstEnd) {
    await Promise.all(Array.from({ length: 10 }, () => api("/tablesdb/db/tables/t/rows/r1")));
    expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: `burst${Date.now()}`, data: { title: "burst" } } }), 201, "burst write");
    peak = Math.max(peak, await activeNow());
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  assert.equal(peak, 2, `the read burst left ${peak} active replica(s)`);
  await new Promise((resolve) => setTimeout(resolve, 3_000));
  let low = 2;
  for (let attempt = 0; attempt < 20 && low !== 1; attempt += 1) {
    expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: `calm${attempt}`, data: { title: "calm" } } }), 201, "calm write");
    low = await activeNow();
    await new Promise((resolve) => setTimeout(resolve, 2_100));
  }
  assert.equal(low, 1, `the idle project kept ${low} active replicas`);
  // The retired replica's lease renewals are refused, naming the active count,
  // so it cannot read again and writes stop waiting for it.
  const renewal = await primaryStore().changesSince("replicated", 0, 1, { ready: true, reads: 0 });
  assert.equal(renewal.retired, true, `the retired replica was offered ${JSON.stringify(renewal).slice(0, 200)}`);
  assert.equal(renewal.replicas, 1, "the refusal names the active count");
  assert.equal(renewal.lease, undefined, "the retired replica got a lease");
  for (let i = 0; i < 10; i += 1) expect(await api("/tablesdb/db/tables/t/rows/r1"), 200, `read after scaling down ${i}`);
  passed("replica_count_follows_the_read_load");

  // Session consistency (`_APP_STORE_CONSISTENCY = session`, Cloudflare D1's
  // read-replication model): with every replica applying shipments 600 ms
  // late, a write answers without waiting for them, and the same client's
  // next reads, which name its bookmark, still see it at once.
  await runtime.setOptions(
    convertV4MiniflareOptions({
      ...options,
      // A 5 s lease keeps a lagging replica serving, and the bookmark objects do
      // not fall back to the primary's position: only the bookmark makes it catch up.
      bindings: { ...options.bindings, _APP_STORE_CONSISTENCY: "session", _APP_STORE_FAULT_APPLY_DELAY_MS: "600", _APP_STORE_REPLICA_LEASE_MS: "5000", _APP_STORE_BOOKMARK_MEMORY_MS: "0" },
    }),
  );
  for (let i = 0; i < 5; i += 1) {
    const started = Date.now();
    expect(await api("/tablesdb/db/tables/t/rows", { method: "POST", body: { rowId: `session${i}`, data: { title: `session ${i}` } } }), 201, `session write ${i}`);
    const took = Date.now() - started;
    assert.ok(took < 600, `a session write waited ${took} ms for replicas that apply 600 ms late`);
    const own = expect(await api(`/tablesdb/db/tables/t/rows/session${i}`), 200, `the client reads its own write ${i}`);
    assert.equal(own.title, `session ${i}`);
    const listed = expect(await api(`/tablesdb/db/tables/t/rows?queries[]=${encodeURIComponent(JSON.stringify({ method: "startsWith", attribute: "$id", values: ["session"] }))}`), 200, `list ${i}`);
    assert.equal(listed.total, i + 1, `the client's list saw ${listed.total} of its ${i + 1} writes`);
  }
  passed("session_writes_skip_replicas_and_clients_read_their_own_writes");

  // A client that signs in reads with its new session at once: the session's
  // write is remembered under the credential the response issued.
  expect(
    await api("/users", { method: "POST", body: { userId: "sessionuser", email: "session.user@example.com", password: "Session-user-pass-1234", name: "Session User" } }),
    201,
    "session user",
  );
  for (let i = 0; i < 3; i += 1) {
    const signIn = await request("/v1/account/sessions/email", { method: "POST", project: "replicated", body: { email: "session.user@example.com", password: "Session-user-pass-1234" } });
    expect(signIn, 201, `sign-in ${i}`);
    const cookie = (signIn.headers.get("set-cookie") ?? "").match(/a_session_replicated=[^;]+/)?.[0];
    assert.ok(cookie, "the sign-in set a session cookie");
    const account = expect(await request("/v1/account", { project: "replicated", headers: { cookie } }), 200, `account right after sign-in ${i}`);
    assert.equal(account.$id, "sessionuser");
    expect(await request("/v1/account/prefs", { method: "PATCH", project: "replicated", headers: { cookie }, body: { prefs: { round: i } } }), 200, `prefs ${i}`);
    const prefs = expect(await request("/v1/account/prefs", { project: "replicated", headers: { cookie } }), 200, `prefs read ${i}`);
    assert.equal(prefs.round, i, `the signed-in client read prefs ${JSON.stringify(prefs)} after writing round ${i}`);
  }
  passed("session_sign_in_reads_its_own_session_at_once");

  console.log(JSON.stringify({ suite: "project-store-replica-proof", scope: "candidate", status: "passed", scenarios }));
} finally {
  await runtime.dispose();
}
