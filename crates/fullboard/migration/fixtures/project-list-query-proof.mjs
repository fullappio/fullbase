// Usage: node crates/fullboard/migration/fixtures/project-list-query-proof.mjs <worker bundle directory> <fresh local D1 state directory>; the proof applies the Worker migrations itself.
//
// Covers the shared project list-query compiler used by the project
// sub-resources: schedule filters/order/keysets/totals, transfer filters and
// ordering, and video-profile search/projection.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-list-query-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const migrations = resolve(fixtures, "../../worker/migrations");
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "project-list-query-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "project-list-query-events" },
    queueConsumers: { "project-list-query-events": { maxBatchSize: 50, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-project-list-query-key",
    },
  }),
);

const digest = (secret) => createHash("sha256").update(secret).digest("hex");

function splitSql(sql) {
  const statements = [];
  let buffer = [];
  let trigger = false;
  for (const raw of sql.split("\n")) {
    const line = raw.replace(/--.*$/, "").trimEnd();
    if (!line.trim()) continue;
    buffer.push(line);
    if (/^\s*CREATE TRIGGER/i.test(line)) trigger = true;
    const joined = buffer.join("\n");
    if (trigger) {
      const last = joined.split("\n").at(-1).trim();
      if (/^END;$/i.test(last)) {
        statements.push(joined);
        buffer = [];
        trigger = false;
      }
    } else if (/;\s*$/.test(line)) {
      statements.push(joined);
      buffer = [];
    }
  }
  if (buffer.length) statements.push(buffer.join("\n"));
  return statements;
}

const cookie = (id) =>
  "a_session_console=" +
  Buffer.from(JSON.stringify({ id, secret: "synthetic-session-" + id })).toString("base64");

async function request(
  method,
  path,
  { json, cookie: session, org, key, mode, headers: extra, status = 200, project = "console" } = {},
) {
  const headers = { "x-appwrite-project": project, ...(extra || {}) };
  if (session) headers.cookie = cookie(session);
  if (org) headers["x-appwrite-organization"] = org;
  if (key) headers["x-appwrite-key"] = key;
  if (mode) headers["x-appwrite-mode"] = mode;
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

/** Build a `queries[]` URL from the reference wire shape. */
function withQueries(path, queries, extra = {}) {
  const params = new URLSearchParams();
  for (const query of queries) params.append("queries[]", JSON.stringify(query));
  for (const [key, value] of Object.entries(extra)) params.set(key, value);
  const encoded = params.toString();
  return encoded ? `${path}?${encoded}` : path;
}

const q = (method, attribute, values) => ({ method, ...(attribute === undefined ? {} : { attribute }), values: values ?? [] });
const query = (method, attribute, ...values) => q(method, attribute, values);
const limit = (value) => q("limit", undefined, [value]);
const cursorAfter = (id) => q("cursorAfter", undefined, [id]);
const cursorDocumentAfter = (id) => q("cursorAfter", undefined, [{ $id: id }]);

/** Walk every page after a cursor and return the ordered ids. */
async function walk(path, queries, key, pageSize, options = {}) {
  const ids = [];
  let cursor = null;
  for (let page = 0; page < 100; page += 1) {
    const pageQueries = [...queries, limit(pageSize)];
    if (cursor) pageQueries.push(cursorAfter(cursor));
    const body = await request("GET", withQueries(path, pageQueries), options);
    const rows = body[key];
    assert.ok(Array.isArray(rows), `${path} returns a ${key} list`);
    if (rows.length === 0) break;
    ids.push(...rows.map((row) => row.$id));
    cursor = rows.at(-1).$id;
    if (rows.length < pageSize) break;
  }
  return ids;
}

const projectKey = "standard_synthetic_project_list_query_key";
const keyScopes = ["project.read", "project.videos.profiles.read", "project.videos.profiles.write"];
const projectKeyProfile = JSON.stringify({ $id: "project-list-query-key", name: "List query proof" });

const pageRows = Array.from({ length: 40 }, (_, index) => {
  const x = index + 1;
  const resourceType = x % 3 === 0 ? "function" : x % 3 === 1 ? "message" : "execution";
  const resourceId =
    x % 4 === 0 ? "page-alpha" : x % 4 === 1 ? "page-beta" : x % 4 === 2 ? "page-gamma" : "page-delta";
  return {
    id: `page-${String(x).padStart(2, "0")}`,
    resourceType,
    resourceId,
    schedule: x % 2 === 0 ? "0 0 * * *" : "30 4 * * *",
    active: x % 2,
    region: x % 3 === 0 ? "eu" : "default",
    createdAt: `2026-02-01T00:00:${String(x).padStart(2, "0")}.000+00:00`,
  };
});

const tieRows = Array.from({ length: 12 }, (_, index) => ({
  id: `tie-${String(index + 1).padStart(2, "0")}`,
  resourceType: "function",
  resourceId: "tie-worker",
  schedule: `tie-${String(12 - index).padStart(2, "0")}`,
  active: 1,
  region: "default",
  createdAt: "2026-03-01T00:00:00.000+00:00",
}));

const sortBy = (rows, keys) =>
  [...rows].sort((left, right) => {
    for (const [key, descending] of keys) {
      if (left[key] === right[key]) continue;
      const delta = left[key] < right[key] ? -1 : 1;
      return descending ? -delta : delta;
    }
    return 0;
  });

let db;
try {
  db = await runtime.getD1Database("PLATFORM");
  for (const file of readdirSync(migrations).filter((file) => file.endsWith(".sql")).sort()) {
    for (const statement of splitSql(readFileSync(resolve(migrations, file), "utf8"))) {
      try {
        await db.exec(statement.replace(/\s+/g, " ").trim());
      } catch (error) {
        // Unrelated modules land migrations continuously; the proof only needs
        // the tables it seeds below and fails loudly if one of those is absent.
        console.warn(`skipping ${file}: ${String(error).split("\n")[0]}`);
      }
    }
  }

  await db.batch([
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES" +
        "('console','owner-a',1,0,1,'{}','{}'),('console','writer-a',1,0,1,'{}','{}')," +
        "('console','member-a',1,0,1,'{}','{}'),('console','owner-b',1,0,1,'{}','{}')",
    ),
    db.prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES" +
        "('console','owner-a','s-owner-a',?,?,?,1)," +
        "('console','writer-a','s-writer-a',?,?,?,1)," +
        "('console','member-a','s-member-a',?,?,?,1)," +
        "('console','owner-b','s-owner-b',?,?,?,1)",
    ).bind(
      digest("synthetic-session-owner-a"),
      Date.now(),
      Date.now() + 86_400_000,
      digest("synthetic-session-writer-a"),
      Date.now(),
      Date.now() + 86_400_000,
      digest("synthetic-session-member-a"),
      Date.now(),
      Date.now() + 86_400_000,
      digest("synthetic-session-owner-b"),
      Date.now(),
      Date.now() + 86_400_000,
    ),
    db.prepare(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES" +
        "('console','org-a','Organization A','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00',101)," +
        "('console','org-b','Organization B','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00',102)",
    ),
    db.prepare(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) VALUES" +
        "('console','m-owner-a','org-a','owner-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-writer-a','org-a','writer-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-member-a','org-a','member-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-owner-b','org-b','owner-b',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')",
    ).bind('["owner"]', '["developer"]', '["member"]', '["owner"]'),
    db.prepare(
      "INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata) VALUES" +
        "('proj-a','Project A','{}',?),('proj-b','Project B','{}',?)",
    ).bind(
      JSON.stringify({
        teamId: "org-a",
        teamInternalId: "101",
        $createdAt: "2026-01-01T00:00:00.000+00:00",
        $updatedAt: "2026-01-01T00:00:00.000+00:00",
      }),
      JSON.stringify({
        teamId: "org-b",
        teamInternalId: "102",
        $createdAt: "2026-01-01T00:00:00.000+00:00",
        $updatedAt: "2026-01-01T00:00:00.000+00:00",
      }),
    ),
    db.prepare("INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)").bind(
      "proj-a",
      "project-list-query-key",
      digest(projectKey),
      JSON.stringify(keyScopes),
      projectKeyProfile,
    ),
  ]);

  const scheduleStatement = db.prepare(
    "INSERT INTO platform_schedules" +
      "(id,project_id,resource_type,resource_id,resource_updated_at,schedule,interval_minutes,active,region,created_at,updated_at) " +
      "VALUES(?1,?2,?3,?4,'2026-01-01T00:00:00.000+00:00',?5,0,?6,?7,?8,?8)",
  );
  const insertRows = (rows) =>
    db.batch(
      rows.map((row) =>
        scheduleStatement.bind(
          row.id,
          "proj-a",
          row.resourceType,
          row.resourceId,
          row.schedule,
          row.active,
          row.region,
          row.createdAt,
        ),
      ),
    );
  await insertRows(pageRows);
  await insertRows(tieRows);
  for (let chunk = 0; chunk < 5; chunk += 1) {
    await db
      .prepare(
        "WITH RECURSIVE many(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM many WHERE n<1000) " +
          "INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_updated_at,schedule,interval_minutes,active,region,created_at,updated_at) " +
          "SELECT 'bulk-'||?1||'-'||printf('%04d',n),'proj-a','function','bulk-worker','2026-01-01T00:00:00.000+00:00','0 0 * * *',0,1,'default','2026-04-01T00:00:00.000+00:00','2026-04-01T00:00:00.000+00:00' FROM many",
      )
      .bind(chunk)
      .run();
  }

  const schedules = "/projects/proj-a/schedules";
  const pageFilter = q("startsWith", "resourceId", ["page-"]);
  const pageOptions = { cookie: "writer-a" };

  // 1. Filter operators: equality, ranges, null checks and the string
  // containment family all run before the page cut.
  const idsWith = async (queries, extra = {}) => {
    const body = await request("GET", withQueries(schedules, [...queries, pageFilter, limit(100)]), {
      ...pageOptions,
      ...extra,
    });
    return body.schedules.map((schedule) => schedule.$id).sort();
  };
  const expectIds = (predicate) => pageRows.filter(predicate).map((row) => row.id).sort();

  assert.deepEqual(
    await idsWith([q("equal", "resourceType", ["function"])]),
    expectIds((row) => row.resourceType === "function"),
  );
  assert.deepEqual(
    await idsWith([q("notEqual", "resourceType", ["function"])]),
    expectIds((row) => row.resourceType !== "function"),
  );
  assert.deepEqual(
    await idsWith([q("between", "$createdAt", ["2026-02-01T00:00:05.000+00:00", "2026-02-01T00:00:10.000+00:00"])]),
    expectIds((row) => row.createdAt >= "2026-02-01T00:00:05.000+00:00" && row.createdAt <= "2026-02-01T00:00:10.000+00:00"),
  );
  assert.deepEqual(
    await idsWith([q("notBetween", "$createdAt", ["2026-02-01T00:00:10.000+00:00", "2026-02-01T00:00:20.000+00:00"])]),
    expectIds((row) => row.createdAt < "2026-02-01T00:00:10.000+00:00" || row.createdAt > "2026-02-01T00:00:20.000+00:00"),
  );
  assert.deepEqual(await idsWith([q("lessThan", "$createdAt", ["2026-02-01T00:00:11.000+00:00"])]), expectIds((row) => row.createdAt < "2026-02-01T00:00:11.000+00:00"));
  assert.deepEqual(await idsWith([q("greaterThanEqual", "$createdAt", ["2026-02-01T00:00:36.000+00:00"])]), expectIds((row) => row.createdAt >= "2026-02-01T00:00:36.000+00:00"));
  assert.deepEqual(await idsWith([q("startsWith", "resourceId", ["page-alpha"])]), expectIds((row) => row.resourceId.startsWith("page-alpha")));
  assert.deepEqual(await idsWith([q("endsWith", "resourceType", ["tion"])]), expectIds((row) => row.resourceType.endsWith("tion")));
  assert.deepEqual(await idsWith([q("contains", "resourceId", ["gamma"])]), expectIds((row) => row.resourceId.includes("gamma")));
  assert.deepEqual(
    await idsWith([q("containsAny", "resourceId", ["alpha", "beta"])]),
    expectIds((row) => row.resourceId.includes("alpha") || row.resourceId.includes("beta")),
  );
  assert.deepEqual(
    await idsWith([q("containsAll", "resourceId", ["page-", "elta"])]),
    expectIds((row) => row.resourceId.includes("page-") && row.resourceId.includes("elta")),
  );
  assert.deepEqual(await idsWith([q("notContains", "resourceId", ["alpha"])]), expectIds((row) => !row.resourceId.includes("alpha")));
  assert.equal((await idsWith([q("isNull", "region")])).length, 0);
  assert.equal((await idsWith([q("isNotNull", "region")])).length, pageRows.length);
  assert.deepEqual(await idsWith([q("equal", "active", ["1", 1])]), expectIds((row) => row.active === 1));
  passed("schedule_filter_operators");

  // 2. Multi-column order is applied in the declared column order.
  const ordered = await request(
    "GET",
    withQueries(schedules, [
      pageFilter,
      q("orderAsc", "active"),
      q("orderDesc", "schedule"),
      q("orderAsc", "$createdAt"),
      limit(100),
    ]),
    pageOptions,
  );
  assert.equal(ordered.schedules.length, pageRows.length);
  assert.deepEqual(
    ordered.schedules.map((schedule) => schedule.$id),
    sortBy(pageRows, [
      ["active", false],
      ["schedule", true],
      ["createdAt", false],
    ]).map((row) => row.id),
  );
  passed("schedule_multi_column_order");

  // 3. Cursor keysets walk every row exactly once, including a non-unique
  // leading order column that relies on the unique tie-break.
  const byActive = await walk(
    schedules,
    [pageFilter, q("orderAsc", "active")],
    "schedules",
    5,
    pageOptions,
  );
  const expectedByActive = sortBy(pageRows, [["active", false]]).map((row) => row.id);
  // Stable insertion order is the tie-break: active=0 rows are the odd ids.
  assert.deepEqual(byActive, expectedByActive);
  assert.equal(new Set(byActive).size, pageRows.length);
  const byCreated = await walk(
    schedules,
    [pageFilter, q("orderDesc", "$createdAt")],
    "schedules",
    7,
    pageOptions,
  );
  assert.deepEqual(
    byCreated,
    sortBy(pageRows, [["createdAt", true]]).map((row) => row.id),
  );

  // A multi-column order whose leading value is unique still pages exactly.
  const byCreatedThenActive = await walk(
    schedules,
    [pageFilter, q("orderAsc", "$createdAt"), q("orderDesc", "active")],
    "schedules",
    9,
    pageOptions,
  );
  assert.deepEqual(
    byCreatedThenActive,
    sortBy(pageRows, [["createdAt", false], ["active", true]]).map((row) => row.id),
  );

  // A cursor may be a plain id or the PHP server-SDK document shape.
  const firstPage = await request(
    "GET",
    withQueries(schedules, [pageFilter, q("orderAsc", "$createdAt"), limit(3)]),
    pageOptions,
  );
  const afterDocument = await request(
    "GET",
    withQueries(schedules, [
      pageFilter,
      q("orderAsc", "$createdAt"),
      limit(3),
      cursorDocumentAfter(firstPage.schedules[0].$id),
    ]),
    pageOptions,
  );
  assert.equal(afterDocument.schedules.some((schedule) => schedule.$id === firstPage.schedules[0].$id), false);
  assert.equal(afterDocument.schedules[0].$id, firstPage.schedules[1].$id);
  const withOffset = await request(
    "GET",
    withQueries(schedules, [
      pageFilter,
      q("orderAsc", "$createdAt"),
      limit(2),
      cursorAfter(firstPage.schedules[0].$id),
      q("offset", undefined, [1]),
    ]),
    pageOptions,
  );
  assert.equal(withOffset.schedules[0].$id, firstPage.schedules[2].$id);
  passed("schedule_cursor_keyset");

  // 4. Random order ignores the cursor boundary but keeps filters and totals.
  const randomA = await request(
    "GET",
    withQueries(schedules, [pageFilter, q("orderRandom"), limit(7)]),
    pageOptions,
  );
  const randomB = await request(
    "GET",
    withQueries(schedules, [pageFilter, q("orderRandom"), limit(7)]),
    pageOptions,
  );
  assert.equal(randomA.schedules.length, 7);
  assert.equal(randomB.schedules.length, 7);
  assert.equal(randomA.total, pageRows.length);
  assert.notDeepEqual(
    randomA.schedules.map((schedule) => schedule.$id),
    randomB.schedules.map((schedule) => schedule.$id),
  );
  passed("schedule_order_random");

  // 5. `select` is not a valid schedule query in the reference collection
  // validator, and unknown methods stay a 400.
  await request(
    "GET",
    withQueries(schedules, [q("select", undefined, ["$id", "schedule"])]),
    { ...pageOptions, status: 400 },
  ).then((body) => assert.equal(body.type, "general_query_invalid"));
  await request("GET", withQueries(schedules, [q("regex", "schedule", ["^0"])]), {
    ...pageOptions,
    status: 400,
  }).then((body) => assert.equal(body.type, "general_query_invalid"));
  passed("schedule_invalid_queries");

  // 6. Totals honour filters, `total=false` skips the count, and the count is
  // capped at APP_LIMIT_COUNT (5000) over 5052 seeded rows.
  const all = await request("GET", schedules, pageOptions);
  assert.equal(all.total, 5000);
  const uncounted = await request("GET", schedules + "?total=false", pageOptions);
  assert.equal(uncounted.total, 0);
  const filteredTotal = await request("GET", withQueries(schedules, [pageFilter, limit(5)]), pageOptions);
  assert.equal(filteredTotal.total, pageRows.length);
  passed("schedule_total_cap");

  // 7. Invalid cursors keep the reference 400 general_cursor_not_found.
  await request("GET", withQueries(schedules, [cursorAfter("missing-schedule")]), {
    ...pageOptions,
    status: 400,
  }).then((body) => assert.equal(body.type, "general_cursor_not_found"));
  passed("schedule_cursor_errors");

  // 8. Transfers use the same compiler for filters, order and cursor.
  const expiry = (days) => new Date(Date.now() + days * 86_400_000).toISOString();
  const transfers = [];
  for (const days of [1, 2, 3]) {
    transfers.push(
      await request("POST", "/organization/transfers", {
        cookie: "owner-b",
        org: "org-b",
        json: { projectId: "proj-b", recipientId: "org-a", expire: expiry(days) },
        status: 201,
      }),
    );
  }
  const transferList = "/organization/transfers";
  const transferOptions = { cookie: "owner-b", org: "org-b" };
  const listedTransfers = await request("GET", transferList, transferOptions);
  assert.equal(listedTransfers.total, 3);
  const recipientFiltered = await request(
    "GET",
    withQueries(transferList, [q("equal", "recipientId", ["org-a"]), limit(10)]),
    transferOptions,
  );
  assert.equal(recipientFiltered.total, 3);
  const expiryFiltered = await request(
    "GET",
    withQueries(transferList, [
      q("between", "expire", [transfers[0].expire, transfers[1].expire]),
      limit(10),
    ]),
    transferOptions,
  );
  assert.equal(expiryFiltered.total, 2);
  const transferOrdered = await request(
    "GET",
    withQueries(transferList, [q("orderDesc", "$createdAt"), limit(10)]),
    transferOptions,
  );
  assert.equal(transferOrdered.transfers.length, 3);
  const transferWalk = await walk(
    transferList,
    [q("orderAsc", "$createdAt")],
    "transfers",
    1,
    transferOptions,
  );
  assert.equal(new Set(transferWalk).size, 3);
  const transferRandom = await request(
    "GET",
    withQueries(transferList, [q("orderRandom"), limit(2)]),
    transferOptions,
  );
  assert.equal(transferRandom.transfers.length, 2);
  await request(
    "GET",
    withQueries(transferList, [q("select", undefined, ["$id"])]),
    { ...transferOptions, status: 400 },
  ).then((body) => assert.equal(body.type, "general_query_invalid"));
  await request("GET", withQueries(transferList, [cursorAfter("missing-transfer")]), {
    ...transferOptions,
    status: 400,
  }).then((body) => assert.equal(body.type, "general_cursor_not_found"));
  passed("transfer_filters_order_cursor");

  // 9. Video profiles expose the top-level search parameter and the query
  // search/notSearch pair; `select` stays rejected by the profile validator.
  const profiles = "/project/videos/profiles";
  const profileOptions = { project: "proj-a", key: projectKey };
  for (const [index, name] of ["alpha 360p", "beta 480p", "gamma 720p", "delta 1080p"].entries()) {
    await request("POST", profiles, {
      ...profileOptions,
      json: {
        name,
        videoBitRate: 400 + index * 100,
        audioBitRate: 64,
        width: 320 + index * 160,
        height: 180 + index * 90,
      },
      status: 201,
    });
  }
  const searched = await request("GET", profiles + "?search=beta", profileOptions);
  assert.equal(searched.total, 1);
  assert.equal(searched.profiles[0].name, "beta 480p");
  const querySearched = await request(
    "GET",
    withQueries(profiles, [q("search", "search", ["gamma"])]),
    profileOptions,
  );
  assert.equal(querySearched.total, 1);
  const notSearched = await request(
    "GET",
    withQueries(profiles, [q("notSearch", "search", ["alpha"])]),
    profileOptions,
  );
  assert.equal(notSearched.total, 3);
  assert.equal(notSearched.profiles.some((profile) => profile.name.startsWith("alpha")), false);
  const containSearch = await request(
    "GET",
    withQueries(profiles, [q("contains", "search", ["delta"])]),
    profileOptions,
  );
  assert.equal(containSearch.total, 1);
  const nullNames = await request(
    "GET",
    withQueries(profiles, [q("isNull", "name")]),
    profileOptions,
  );
  assert.equal(nullNames.total, 0);
  const nonNullNames = await request(
    "GET",
    withQueries(profiles, [q("isNotNull", "name")]),
    profileOptions,
  );
  assert.equal(nonNullNames.total, 4);
  await request("GET", withQueries(profiles, [q("select", undefined, ["$id", "name"])]), {
    ...profileOptions,
    status: 400,
  }).then((body) => assert.equal(body.type, "general_query_invalid"));
  passed("video_profile_search_and_projection");

  // 10. Video profile cursors and random order run through the same plan.
  const profileWalk = await walk(
    profiles,
    [q("orderDesc", "$createdAt")],
    "profiles",
    2,
    profileOptions,
  );
  assert.equal(profileWalk.length, 4);
  assert.equal(new Set(profileWalk).size, 4);
  const profileRandom = await request(
    "GET",
    withQueries(profiles, [q("orderRandom"), limit(2)]),
    profileOptions,
  );
  assert.equal(profileRandom.profiles.length, 2);
  assert.equal(profileRandom.total, 4);
  passed("video_profile_cursor_and_random");

  process.stdout.write(
    JSON.stringify({ suite: "project-list-query-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}