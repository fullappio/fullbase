// Console admin access proof.
//
// `mode=admin` used to return 501 from `access::require_project` on every
// project route. A console session now resolves through the same `GRANTED`
// predicate the console/admin module grants use: a confirmed organization
// membership on the project's team, a role allowed to manage the project, and
// the project's own read permission. The proof covers:
//   - a console owner reading a project's users (200)
//   - the same admin against a project their organization does not own (401)
//   - a plain project user sending `mode=admin` without a console session (401)
//   - an ordinary project session still using the ordinary path (200)
//   - the owner's server-side writes the Console issues in admin mode: create,
//     update, read (with its MFA factors) and delete a user; create, update, list files of and delete
//     a bucket; create a TablesDB varchar column and index. Each statement
//     re-proves the session through `project::GRANTED`, so the same calls from
//     a console user outside the organization, or against a project of another
//     organization, stay 401 `user_unauthorized`
//   - `GET /v1/usage/events` and `/v1/usage/gauges` with `dimensions[]`, with
//     and without `interval` (the dimension alias used to reach GROUP BY as
//     `expr AS dN`, a D1 syntax error and a 500)
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/console-admin-access-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-console-admin-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

// The reference `UsageDataPoint` model answers every rule: `time`, `value`,
// then each dimension, null unless the point is broken down by it
// (src/Appwrite/Utopia/Response/Model/UsageDataPoint.php).
const POINT_DIMENSIONS = [
  "path", "method", "status", "service", "country", "region", "hostname", "ip", "protocol", "accept",
  "acceptLanguage", "queryKeys", "osName", "clientType", "clientName", "sdk", "sdkVersion", "deviceName",
  "resourceId", "resourceType", "ordinal",
];
const points = (list) =>
  list.map((point) => ({ time: null, value: 0, ...Object.fromEntries(POINT_DIMENSIONS.map((name) => [name, null])), ...point }));

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node console-admin-access-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "console-admin-a";
const projectB = "console-admin-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const consoleSecret = "synthetic-console-admin-session";
const plainSecret = "synthetic-console-plain-user-session";
const outsiderSecret = "synthetic-console-outsider-session";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "console-admin-access-proof:" + scenario, status: "passed" });

rmSync(dataDirectory, { recursive: true, force: true });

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
    queueProducers: { EVENTS: "console-admin-events" },
    queueConsumers: { "console-admin-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-console-admin-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

function profile(id) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email: `${id}@example.test`,
    emailVerification: true,
    phone: "",
    phoneVerification: false,
    labels: [],
    status: true,
    mfa: false,
    prefs: {},
  };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}',?)",
    projectA,
    JSON.stringify({ teamId: "console-admin-team" }),
  );
  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}',?)",
    projectB,
    JSON.stringify({ teamId: "console-other-team" }),
  );

  for (const [project, id, secret] of [
    ["console", "console-admin", consoleSecret],
    ["console", "console-outsider", outsiderSecret],
    [projectA, "project-plain", plainSecret],
  ]) {
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
      project,
      id,
      JSON.stringify(profile(id)),
      `${project}.${id}@example.test`,
    );
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      project,
      id,
      `${id}-session`,
      sha256(secret),
      now - 60_000,
      now + 86_400_000,
    );
  }

  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console',?,?,?,?)",
    "console-admin-team",
    "Console admin team",
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console',?,?,?,?,1,?,?,?,?)",
    "console-admin-membership",
    "console-admin-team",
    "console-admin",
    JSON.stringify(["owner"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );

  const consoleSession = sessionCredential("console-admin", consoleSecret);
  const plainSession = sessionCredential("project-plain", plainSecret);
  const outsiderSession = sessionCredential("console-outsider", outsiderSecret);

  async function request(path, options = {}) {
    const { project = projectA, session, mode, ip = "198.51.100.97", headers = {}, method = "GET", body } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (session) merged["x-appwrite-session"] = session;
    if (mode) merged["x-appwrite-mode"] = mode;
    if (ip) merged["cf-connecting-ip"] = ip;
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
    const text = await response.text();
    let json = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {
      json = null;
    }
    return { status: response.status, headers: response.headers, text, json };
  }

  function expect(response, status, type, label) {
    assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
    if (type) {
      assert.equal(response.json?.type, type, `${label}: expected type ${type}, got ${JSON.stringify(response.json)}`);
    }
    passed(label);
    return response;
  }

  // ---- console admin ------------------------------------------------------

  const adminUsers = await request("/v1/users", { mode: "admin", session: consoleSession });
  expect(adminUsers, 200, null, "console_admin_reads_project_users");
  assert.ok(Array.isArray(adminUsers.json.users), "users payload");

  // The same console session has no membership on project B's team.
  expect(
    await request("/v1/users", { project: projectB, mode: "admin", session: consoleSession }),
    401,
    "user_unauthorized",
    "foreign_project_admin_refused",
  );

  // ---- console admin writes ------------------------------------------------

  const admin = (path, method, body, extra = {}) =>
    request(path, { mode: "admin", session: consoleSession, method, body, ...extra });
  const outsider = (path, method, body) =>
    request(path, { mode: "admin", session: outsiderSession, method, body });
  const foreign = (path, method, body) =>
    request(path, { project: projectB, mode: "admin", session: consoleSession, method, body });
  const refused = async (label, path, method, body) => {
    expect(await outsider(path, method, body), 401, "user_unauthorized", `${label}_outsider_refused`);
    expect(await foreign(path, method, body), 401, "user_unauthorized", `${label}_foreign_project_refused`);
  };

  // Users: POST /v1/users, PATCH name, GET, DELETE.
  const userBody = { userId: "admin-made-user", email: "admin-made@example.test", password: "Analytical-1843", name: "Ada" };
  await refused("users_create", "/v1/users", "POST", userBody);
  const created = expect(await admin("/v1/users", "POST", userBody), 201, null, "console_admin_creates_user");
  assert.equal(created.json.$id, "admin-made-user");
  assert.equal(created.json.email, "admin-made@example.test");
  await refused("users_update", "/v1/users/admin-made-user/name", "PATCH", { name: "Mallory" });
  const renamed = expect(
    await admin("/v1/users/admin-made-user/name", "PATCH", { name: "Ada Lovelace" }),
    200,
    null,
    "console_admin_updates_user",
  );
  assert.equal(renamed.json.name, "Ada Lovelace");
  const token = expect(
    await admin("/v1/users/admin-made-user/tokens", "POST", {}),
    201,
    null,
    "console_admin_creates_user_token",
  );
  assert.ok(typeof token.json.secret === "string" && token.json.secret.length > 0, "privileged admin sees the token secret");
  await refused("users_mfa_factors", "/v1/users/admin-made-user/mfa/factors", "GET");
  const factors = expect(
    await admin("/v1/users/admin-made-user/mfa/factors", "GET"),
    200,
    null,
    "console_admin_lists_user_mfa_factors",
  );
  assert.deepEqual(factors.json, { totp: false, phone: false, email: false, recoveryCode: false, custom: false });
  const read = expect(await admin("/v1/users/admin-made-user", "GET"), 200, null, "console_admin_reads_created_user");
  assert.equal(read.json.name, "Ada Lovelace");
  await refused("users_delete", "/v1/users/admin-made-user", "DELETE");
  expect(await admin("/v1/users/admin-made-user", "DELETE"), 204, null, "console_admin_deletes_user");
  expect(await admin("/v1/users/admin-made-user", "GET"), 404, "user_not_found", "deleted_user_gone");

  // Storage: POST, PUT, GET files, DELETE /v1/storage/buckets.
  const bucketBody = { bucketId: "admin-bucket", name: "Admin bucket" };
  await refused("buckets_create", "/v1/storage/buckets", "POST", bucketBody);
  const bucket = expect(await admin("/v1/storage/buckets", "POST", bucketBody), 201, null, "console_admin_creates_bucket");
  assert.equal(bucket.json.$id, "admin-bucket");
  assert.deepEqual(bucket.json.$permissions, []);
  await refused("buckets_update", "/v1/storage/buckets/admin-bucket", "PUT", { name: "Mallory" });
  const updatedBucket = expect(
    await admin("/v1/storage/buckets/admin-bucket", "PUT", { name: "Admin bucket 2" }),
    200,
    null,
    "console_admin_updates_bucket",
  );
  assert.equal(updatedBucket.json.name, "Admin bucket 2");
  const bucketList = expect(await admin("/v1/storage/buckets", "GET"), 200, null, "console_admin_lists_buckets");
  assert.deepEqual(bucketList.json.buckets.map((entry) => entry.$id), ["admin-bucket"], "admin sees an ACL-less bucket");
  const files = expect(
    await admin("/v1/storage/buckets/admin-bucket/files", "GET"),
    200,
    null,
    "console_admin_lists_bucket_files",
  );
  assert.equal(files.json.total, 0);
  await refused("buckets_delete", "/v1/storage/buckets/admin-bucket", "DELETE");
  expect(await admin("/v1/storage/buckets/admin-bucket", "DELETE"), 204, null, "console_admin_deletes_bucket");
  expect(
    await admin("/v1/storage/buckets/admin-bucket", "GET"),
    404,
    "storage_bucket_not_found",
    "deleted_bucket_gone",
  );

  // TablesDB: the database and table already worked in admin mode; the column
  // and index writes are the ones that required a project key.
  expect(
    await admin("/v1/tablesdb", "POST", { databaseId: "admin-db", name: "Admin DB" }),
    201,
    null,
    "console_admin_creates_database",
  );
  expect(
    await admin("/v1/tablesdb/admin-db/tables", "POST", { tableId: "books", name: "Books" }),
    201,
    null,
    "console_admin_creates_table",
  );
  const columnPath = "/v1/tablesdb/admin-db/tables/books/columns/varchar";
  const columnBody = { key: "title", size: 255, required: false };
  await refused("columns_create", columnPath, "POST", columnBody);
  const column = expect(await admin(columnPath, "POST", columnBody), 202, null, "console_admin_creates_varchar_column");
  assert.equal(column.json.key, "title");
  assert.equal(column.json.type, "varchar");
  let columnState = null;
  for (let attempt = 0; attempt < 120 && columnState?.status !== "available"; attempt += 1) {
    if (attempt > 0) await new Promise((resolve) => setTimeout(resolve, 100));
    columnState = (await admin("/v1/tablesdb/admin-db/tables/books/columns/title", "GET")).json;
    assert.notEqual(columnState?.status, "failed", `column failed: ${JSON.stringify(columnState)}`);
  }
  assert.equal(columnState?.status, "available", "admin-created column becomes available");
  const indexBody = { key: "title_index", type: "key", columns: ["title"] };
  await refused("indexes_create", "/v1/tablesdb/admin-db/tables/books/indexes", "POST", indexBody);
  const index = expect(
    await admin("/v1/tablesdb/admin-db/tables/books/indexes", "POST", indexBody),
    202,
    null,
    "console_admin_creates_index",
  );
  assert.equal(index.json.key, "title_index");

  // Usage with dimensions, the Console's "top paths" card and its gauges.
  const minute = 60_000;
  const base = Math.floor(now / 3_600_000) * 3_600_000 - 3_600_000;
  for (const [path, value, offset] of [
    ["/v1/users", 300, 0],
    ["/v1/users", 200, 2 * minute],
    ["/v1/storage", 700, 3 * minute],
    ["/v1/locale", 50, 4 * minute],
  ]) {
    await exec(
      "INSERT INTO platform_usage_events(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,?)",
      projectA,
      "network.inbound",
      base + offset,
      value,
      JSON.stringify({ path, method: "GET" }),
    );
  }
  await exec(
    "INSERT INTO platform_usage_events(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,?)",
    projectB,
    "network.inbound",
    base,
    9_999,
    JSON.stringify({ path: "/v1/users", method: "GET" }),
  );
  for (const [resourceId, value, offset] of [
    ["bucket-a", 10, 0],
    ["bucket-a", 12, minute],
    ["bucket-b", 40, 0],
  ]) {
    await exec(
      "INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,?)",
      projectA,
      "buckets.files",
      base + offset,
      value,
      JSON.stringify({ resourceId, resourceType: "bucket" }),
    );
  }
  const window = `startAt=${encodeURIComponent(new Date(base - minute).toISOString())}` +
    `&endAt=${encodeURIComponent(new Date(base + 10 * minute).toISOString())}`;
  const topPaths =
    `/v1/usage/events?metrics[0]=network.inbound&dimensions[0]=path&${window}&orderBy=value&orderDir=desc&limit=6`;
  expect(await outsider(topPaths, "GET"), 401, "user_unauthorized", "usage_events_outsider_refused");
  const top = expect(await admin(topPaths, "GET"), 200, null, "usage_events_dimensions_without_interval");
  assert.deepEqual(top.json, {
    interval: "",
    metrics: [
      {
        metric: "network.inbound",
        points: points([
          { value: 700, path: "/v1/storage" },
          { value: 500, path: "/v1/users" },
          { value: 50, path: "/v1/locale" },
        ]),
      },
    ],
  });
  const limited = expect(
    await admin(topPaths.replace("limit=6", "limit=2&offset=1"), "GET"),
    200,
    null,
    "usage_events_dimensions_paged",
  );
  assert.deepEqual(limited.json.metrics[0].points, points([
    { value: 500, path: "/v1/users" },
    { value: 50, path: "/v1/locale" },
  ]));
  const hourly = expect(
    await admin(
      `/v1/usage/events?metrics[0]=network.inbound&dimensions[0]=path&dimensions[1]=method&interval=1h&${window}` +
        "&orderBy=value&orderDir=asc",
      "GET",
    ),
    200,
    null,
    "usage_events_dimensions_with_interval",
  );
  const bucketTime = new Date(base).toISOString().replace("Z", "+00:00");
  assert.equal(hourly.json.interval, "1h");
  assert.deepEqual(
    hourly.json.metrics[0].points.map(({ value, path, method, time }) => ({ value, path, method, hour: time?.slice(0, 13) })),
    [
      { value: 50, path: "/v1/locale", method: "GET", hour: bucketTime.slice(0, 13) },
      { value: 500, path: "/v1/users", method: "GET", hour: bucketTime.slice(0, 13) },
      { value: 700, path: "/v1/storage", method: "GET", hour: bucketTime.slice(0, 13) },
    ],
  );
  const gauges = expect(
    await admin(`/v1/usage/gauges?metrics[0]=buckets.files&dimensions[0]=resourceId&${window}&orderDir=desc`, "GET"),
    200,
    null,
    "usage_gauges_dimensions_latest",
  );
  assert.deepEqual(
    gauges.json.metrics[0].points.map(({ value, resourceId }) => ({ value, resourceId })),
    [
      { value: 40, resourceId: "bucket-b" },
      { value: 12, resourceId: "bucket-a" },
    ],
  );
  const peaks = expect(
    await admin(
      `/v1/usage/gauges?metrics[0]=buckets.files&dimensions[0]=resourceId&aggregate=max&interval=1h&${window}` +
        "&orderBy=value&orderDir=asc",
      "GET",
    ),
    200,
    null,
    "usage_gauges_dimensions_max",
  );
  assert.deepEqual(
    peaks.json.metrics[0].points.map(({ value, resourceId }) => ({ value, resourceId })),
    [
      { value: 12, resourceId: "bucket-a" },
      { value: 40, resourceId: "bucket-b" },
    ],
  );

  // ---- plain project user -------------------------------------------------

  expect(
    await request("/v1/users", { mode: "admin", session: plainSession }),
    401,
    "user_unauthorized",
    "plain_user_admin_mode_refused",
  );
  expect(
    await request("/v1/account", { session: plainSession }),
    200,
    null,
    "plain_user_ordinary_path_unchanged",
  );

  process.stdout.write(
    JSON.stringify({ suite: "console-admin-access-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}