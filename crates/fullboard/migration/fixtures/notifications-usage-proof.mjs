// Notifications and usage proof.
//
// Exercises `/v1/notifications` (list, get, update, cursor pagination, ownership
// and reference roles), the public Appwrite logo with its tracking token, and
// `/v1/usage/events` + `/v1/usage/gauges` over the local D1 store and the
// request tables the Worker already writes.
//
// Run after building the Worker and applying the migrations in a fresh local
// state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-notifications-usage-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-notifications-usage-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/notifications-usage-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-notifications-usage-state/v3
//
// The state directory is reused to boot the Worker once more with
// `_APP_USAGE_STATS=disabled`; the usage routes must then answer the reference
// 403 `general_usage_disabled`.

import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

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
  throw new Error(
    "Usage: node notifications-usage-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const consoleProject = "console";
const project = "notifications-usage";
const otherProject = "notifications-usage-other";
const key = "standard_synthetic_notifications_usage";
const readOnlyKey = "standard_synthetic_notifications_usage_reader";
const trackingSecret = "synthetic-notification-tracking-secret";
const owner = "proof-owner";
const stranger = "proof-stranger";
const pager = "proof-pager";
const sorter = "proof-sorter";
const bulk = "proof-bulk";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "notifications-usage-proof:" + scenario, status: "passed" });

function options(bindings) {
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
    queueProducers: { EVENTS: "notifications-usage-events" },
    queueConsumers: { "notifications-usage-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-notifications-usage-key",
      _APP_NOTIFICATIONS_TRACKING_SECRET: trackingSecret,
      ...bindings,
    },
  });
}

async function boot(bindings) {
  const runtime = new Miniflare(options(bindings));
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

const digest = (value) => createHash("sha256").update(value).digest("hex");
const secret = (value) => digest(value + "-session");

function sessionCookie(user, session) {
  const credential = Buffer.from(JSON.stringify({ id: user, secret: session })).toString("base64");
  return "a_session_console=" + encodeURIComponent(credential);
}

async function seed(db) {
  const ownerSession = "owner-session-secret";
  const strangerSession = "stranger-session-secret";
  const pagerSession = "pager-session-secret";
  const sorterSession = "sorter-session-secret";
  const bulkSession = "bulk-session-secret";
  const user = (id, session) =>
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES('console',?,1,0,1,'{}',?)",
      )
      .bind(id, JSON.stringify({ name: id, email: `${id}@example.test` }));
  const sessionRow = (id, value) =>
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) " +
          "VALUES('console',?,?,?,?,?,1)",
      )
      .bind(id, id + "-session", digest(value), Date.now(), Date.now() + 86_400_000);

  const notification = (tenant, id, targetUser, fields = {}) =>
    db
      .prepare(
        `INSERT INTO platform_notifications(
           project_id,target_project_id,target_project_sequence,id,message_id,recipient_hash,type,channel,
           resource_type,resource_id,resource_internal_id,parent_resource_type,parent_resource_id,
           parent_resource_internal_id,team_id,team_internal_id,title,body,read,first_seen,last_seen,
           permissions,created_at,updated_at
         ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
      )
      .bind(
        tenant,
        fields.projectId ?? project,
        fields.projectInternalId ?? "1",
        id,
        fields.messageId ?? "message-" + id,
        fields.recipientHash ?? "recipient-" + id,
        fields.type ?? "info",
        fields.channel ?? "console",
        fields.resourceType ?? "users",
        fields.resourceId ?? targetUser,
        fields.resourceInternalId ?? "1",
        fields.parentResourceType ?? "projects",
        fields.parentResourceId ?? project,
        fields.parentResourceInternalId ?? "1",
        fields.teamId ?? "",
        fields.teamInternalId ?? "",
        fields.title ?? "Proof notification " + id,
        fields.body ?? "Synthetic notification body.",
        fields.read ? 1 : 0,
        null,
        null,
        JSON.stringify(fields.permissions ?? userIdPermissions(targetUser)),
        stamp,
        stamp,
      );

  const userIdPermissions = (id) => [
    `read("user:${id}")`,
    `update("user:${id}")`,
    `delete("user:${id}")`,
  ];

  await db.batch([
    user(owner, ownerSession),
    user(stranger, strangerSession),
    user(pager, pagerSession),
    user(sorter, sorterSession),
    user(bulk, bulkSession),
    sessionRow(owner, ownerSession),
    sessionRow(stranger, strangerSession),
    sessionRow(pager, pagerSession),
    sessionRow(sorter, sorterSession),
    sessionRow(bulk, bulkSession),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(otherProject),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(key), '["usage.read","users.write","buckets.write","files.write"]'),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(readOnlyKey), '["project.read"]'),
    db
      .prepare(
        "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console','team-a','Team A',?,?)",
      )
      .bind(stamp, stamp),
    db
      .prepare(
        "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) " +
          "VALUES('console','membership-a','team-a',?,'[\"owner\"]',1,?,?,?)",
      )
      .bind(owner, stamp, stamp, stamp),
  ]);

  // Console notification center rows.
  await notification("console", "owner-alert", owner).run();
  await notification("console", "owner-read", owner, { read: true, title: "Already read" }).run();
  await notification("console", "owner-paged-1", pager).run();
  await notification("console", "owner-paged-2", pager).run();
  await notification("console", "owner-paged-3", pager).run();
  await notification("console", "stranger-alert", stranger).run();
  await notification("console", "team-alert", "", {
    resourceType: "teams",
    resourceId: "team-a",
    resourceInternalId: "1",
    title: "Team alert",
    permissions: ['read("team:team-a")', 'update("team:team-a/owner")'],
  }).run();
  await notification("console", "owner-track", owner, {
    messageId: "track-message",
    recipientHash: "track-recipient",
    title: "Tracked alert",
  }).run();
  await notification("console", "race-alert", owner, { title: "Concurrent alert" }).run();
  await notification("console", "sort-1", sorter).run();
  await notification("console", "sort-2", sorter).run();
  await notification("console", "sort-3", sorter).run();
  await db
    .prepare(
      "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<5001) " +
        "INSERT INTO platform_notifications(" +
        "project_id,target_project_id,target_project_sequence,id,message_id,recipient_hash,type,channel," +
        "resource_type,resource_id,resource_internal_id,parent_resource_type,parent_resource_id," +
        "parent_resource_internal_id,title,body,read,permissions,created_at,updated_at) " +
        "SELECT 'console',?, '1', 'bulk-' || printf('%05d',x), '', '', 'info', 'console', " +
        "'users', ?, '1', 'projects', ?, '1', 'Bulk', 'Bulk', 0, " +
        "json_array('read(\"user:proof-bulk\")', 'update(\"user:proof-bulk\")'), ?, ? FROM n",
    )
    .bind(project, bulk, project, stamp, stamp)
    .run();
  await notification(otherProject, "foreign-alert", owner, { projectId: otherProject }).run();

  // Usage series written by the usage pipeline.
  const usageEvent = (tenant, metric, time, value, dimensions) =>
    db
      .prepare(
        "INSERT INTO platform_usage_events(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,?)",
      )
      .bind(tenant, metric, time, value, JSON.stringify(dimensions));
  const usageGauge = (tenant, metric, time, value, dimensions) =>
    db
      .prepare(
        "INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,?)",
      )
      .bind(tenant, metric, time, value, JSON.stringify(dimensions));
  const at = (hour, minute = 0) => Date.parse(`2026-01-01T${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}:00.000Z`);
  await db.batch([
    usageEvent(project, "proof.events", at(0, 15), 2, { resourceType: "database", resourceId: "db-a" }),
    usageEvent(project, "proof.events", at(0, 45), 3, { resourceType: "database", resourceId: "db-a" }),
    usageEvent(project, "proof.events", at(2, 10), 5, { resourceType: "bucket", resourceId: "bucket-a" }),
    usageEvent(otherProject, "proof.events", at(0, 20), 100, { resourceType: "database", resourceId: "db-a" }),
    usageGauge(project, "proof.gauge", at(0, 10), 10, { resourceId: "bucket-a", resourceType: "bucket" }),
    usageGauge(project, "proof.gauge", at(0, 50), 30, { resourceId: "bucket-a", resourceType: "bucket" }),
    usageGauge(project, "proof.gauge", at(2, 30), 20, { resourceId: "bucket-a", resourceType: "bucket" }),
  ]);

  // Request tables the Worker writes: a site and a function, then their logs.
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?,?,?,?)",
      )
      .bind(project, "site", "site-a", "1"),
    db
      .prepare(
        "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES(?,?,?,?)",
      )
      .bind(project, "function", "fn-a", "1"),
  ]);
  const siteLog = (id, time) =>
    db
      .prepare(
        "INSERT INTO platform_site_logs(project_id,site_id,site_sequence,id,created_at_ms,source_order,response) VALUES(?,?,?,?,?,?,?)",
      )
      .bind(
        project,
        "site-a",
        "1",
        id,
        time,
        time,
        JSON.stringify({
          $id: id,
          resourceType: "sites",
          resourceId: "site-a",
          status: "completed",
          requestMethod: "GET",
          requestPath: "/asset-" + id,
          responseStatusCode: 200,
        }),
      );
  await db.batch([siteLog("site-log-1", at(0, 20)), siteLog("site-log-2", at(0, 40))]);
  await db
    .prepare(
      "INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response) " +
        "VALUES(?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      "fn-a",
      "1",
      "execution-1",
      at(2, 30),
      at(2, 30),
      JSON.stringify({ $id: "execution-1", status: "completed", resourceType: "functions", resourceId: "fn-a" }),
    )
    .run();

  // A message reaching a terminal status produces the messages.sent event.
  await db
    .prepare(
      "INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data) " +
        "VALUES(?,?,?,?,?,'email','processing','{}')",
    )
    .bind(project, "proof-message", 1, stamp, stamp)
    .run();
  await db
    .prepare(
      "UPDATE platform_messaging_messages SET status='sent', delivered_at=?, updated_at=? WHERE (project_id,id)=(?,?)",
    )
    .bind("2026-01-01T02:15:00.000Z", "2026-01-01T02:15:00.000Z", project, "proof-message")
    .run();

  // A ready storage snapshot for the live `files.storage` gauge.
  const now = Date.now();
  await db
    .prepare("INSERT INTO platform_storage_buckets(project_id,id,generation,policy_revision,response) VALUES(?,?,?,0,'{}')")
    .bind(project, "bucket-a", "generation-a")
    .run();
  for (const [index, size] of [100, 200].entries()) {
    await db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response) " +
          "VALUES(?,?,?,?,?,'ready',?,?)",
      )
      .bind(
        project,
        "bucket-a",
        "generation-a",
        "file-" + index,
        `bucket-a/file-${index}`,
        now,
        JSON.stringify({ $id: "file-" + index, sizeOriginal: size, sizeActual: size }),
      )
      .run();
  }

  return { ownerSession, strangerSession, pagerSession, sorterSession, bulkSession };
}

function client(runtime) {
  return async function request(path, { cookie, key: apiKey = key, method = "GET", body } = {}) {
    const headers = { "x-appwrite-project": project };
    if (cookie) {
      headers["x-appwrite-project"] = consoleProject;
      headers.cookie = cookie;
    }
    if (apiKey && !cookie) {
      headers["x-appwrite-key"] = apiKey;
    }
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    const json = (response.headers.get("content-type") ?? "").includes("application/json");
    return { status: response.status, headers: response.headers, text, body: json && text ? JSON.parse(text) : text || null };
  };
}

let uploadSequence = 0;
async function upload(bucket, bytes) {
  uploadSequence += 1;
  const boundary = "notifications-usage-" + uploadSequence;
  const fileId = "usage-live-file";
  const body = Buffer.concat([
    Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}\r\n`),
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="live.txt"\r\n` +
        "Content-Type: text/plain\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  const response = await runtime.dispatchFetch(`http://127.0.0.1/v1/storage/buckets/${bucket}/files`, {
    method: "POST",
    headers: {
      "x-appwrite-project": project,
      "x-appwrite-key": key,
      "content-type": `multipart/form-data; boundary=${boundary}`,
    },
    body,
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

function trackingToken(claims) {
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const header = encode({ typ: "JWT", alg: "HS256" });
  const payload = encode({ ...claims, purpose: "notification_track", exp: Math.floor(Date.now() / 1000) + 600 });
  const signature = createHmac("sha256", trackingSecret).update(header + "." + payload).digest("base64url");
  return header + "." + payload + "." + signature;
}

const base = await boot({});
let runtime = base.runtime;
const { ownerSession, strangerSession, pagerSession, sorterSession, bulkSession } = await seed(base.db);
try {
  const request = client(runtime);
  const ownerCookie = sessionCookie(owner, ownerSession);
  const strangerCookie = sessionCookie(stranger, strangerSession);
  const pagerCookie = sessionCookie(pager, pagerSession);
  const sorterCookie = sessionCookie(sorter, sorterSession);
  const bulkCookie = sessionCookie(bulk, bulkSession);

  // 1. List keeps only the caller's console user notifications.
  const list = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(list.status, 200);
  assert.deepEqual(list.body.notifications.map((entry) => entry.$id), [
    "owner-alert",
    "owner-read",
    "owner-track",
    "race-alert",
  ]);
  assert.equal(list.body.total, 4);
  assert.equal(list.body.notifications[1].read, true);
  assert.equal(list.body.notifications[2].read, false);
  assert.equal(list.body.notifications[0].projectId, project);
  assert.equal(list.body.notifications[0].channel, "console");
  passed("list_own_console_notifications");

  const hidden = await request("/v1/notifications?total=false", { cookie: strangerCookie });
  assert.equal(hidden.status, 200);
  assert.deepEqual(hidden.body.notifications.map((entry) => entry.$id), ["stranger-alert"]);
  assert.equal(hidden.body.total, 0);
  passed("list_total_and_project_isolation");

  // 2. Single read is limited to the caller's own notification.
  const single = await request("/v1/notifications/owner-alert", { cookie: ownerCookie });
  assert.equal(single.status, 200);
  assert.equal(single.body.$id, "owner-alert");
  assert.equal(single.body.read, false);
  const foreign = await request("/v1/notifications/stranger-alert", { cookie: ownerCookie });
  assert.equal(foreign.status, 404);
  assert.equal(foreign.body.type, "document_not_found");
  passed("get_own_notification_only");

  // 3. Update flips read and the list reflects it.
  const update = await request("/v1/notifications/owner-alert", {
    cookie: ownerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(update.status, 200);
  assert.equal(update.body.read, true);
  const refreshed = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(refreshed.body.notifications.find((entry) => entry.$id === "owner-alert").read, true);
  passed("mark_own_notification_read");

  const denied = await request("/v1/notifications/stranger-alert", {
    cookie: ownerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(denied.status, 401);
  assert.equal(denied.body.type, "user_unauthorized");
  const missing = await request("/v1/notifications/does-not-exist", {
    cookie: ownerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(missing.status, 404);
  assert.equal(missing.body.type, "document_not_found");
  passed("update_ownership_denied");

  // 4. Team alerts follow the stored reference roles.
  const team = await request("/v1/notifications/team-alert", {
    cookie: ownerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(team.status, 200);
  assert.equal(team.body.read, true);
  const teamDenied = await request("/v1/notifications/team-alert", {
    cookie: strangerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(teamDenied.status, 401);
  passed("team_role_update");

  // 5. Concurrent reads and writes keep the permission predicate in the UPDATE.
  const concurrent = [];
  for (let index = 0; index < 8; index += 1) {
    concurrent.push(
      request("/v1/notifications/race-alert", { cookie: ownerCookie }).then((response) => ({ kind: "read", response })),
    );
    concurrent.push(
      request("/v1/notifications/race-alert", {
        cookie: ownerCookie,
        method: "PATCH",
        body: { read: index % 2 === 0 },
      }).then((response) => ({ kind: "owner", index, response })),
    );
    concurrent.push(
      request("/v1/notifications/race-alert", {
        cookie: strangerCookie,
        method: "PATCH",
        body: { read: true },
      }).then((response) => ({ kind: "stranger", response })),
    );
  }
  for (const entry of await Promise.all(concurrent)) {
    if (entry.kind === "stranger") {
      assert.equal(entry.response.status, 401, "a concurrent stranger write must stay refused");
    } else if (entry.kind === "read") {
      assert.equal(entry.response.status, 200);
      assert.equal(typeof entry.response.body.read, "boolean");
    } else {
      assert.equal(entry.response.status, 200);
      assert.equal(entry.response.body.read, entry.index % 2 === 0, "RETURNING reports this write");
    }
  }
  const raced = await request("/v1/notifications/race-alert", { cookie: ownerCookie });
  assert.equal(raced.status, 200);
  assert.equal(typeof raced.body.read, "boolean");
  passed("concurrent_update_is_atomic");

  // 5. Cursor pagination walks the sequence order.
  const first = await request(
    "/v1/notifications?queries=" + encodeURIComponent('{"method":"limit","values":[1]}'),
    { cookie: pagerCookie },
  );
  assert.equal(first.status, 200);
  assert.deepEqual(first.body.notifications.map((entry) => entry.$id), ["owner-paged-1"]);
  assert.equal(first.body.total, 3);
  const second = await request(
    "/v1/notifications?queries=" +
      encodeURIComponent('{"method":"limit","values":[1]}') +
      "&queries=" +
      encodeURIComponent('{"method":"cursorAfter","attribute":"$id","values":["owner-paged-1"]}'),
    { cookie: pagerCookie },
  );
  assert.equal(second.status, 200);
  assert.deepEqual(second.body.notifications.map((entry) => entry.$id), ["owner-paged-2"]);
  passed("cursor_pagination");

  // 5b. Totals are capped at the reference count limit.
  const capped = await request("/v1/notifications", { cookie: bulkCookie });
  assert.equal(capped.status, 200);
  assert.equal(capped.body.total, 5000);
  assert.equal(capped.body.notifications.length, 25);
  const cappedOff = await request("/v1/notifications?total=false", { cookie: bulkCookie });
  assert.equal(cappedOff.body.total, 0);
  passed("pagination_total_cap");

  // 5c. Equal order values fall back to `$sequence` in the leading direction.
  const tiedDesc = await request(
    "/v1/notifications?queries=" + encodeURIComponent('{"method":"orderDesc","attribute":"$createdAt"}'),
    { cookie: sorterCookie },
  );
  assert.equal(tiedDesc.status, 200);
  assert.deepEqual(tiedDesc.body.notifications.map((entry) => entry.$id), ["sort-3", "sort-2", "sort-1"]);
  const tiedAsc = await request(
    "/v1/notifications?queries=" + encodeURIComponent('{"method":"orderAsc","attribute":"$createdAt"}'),
    { cookie: sorterCookie },
  );
  assert.deepEqual(tiedAsc.body.notifications.map((entry) => entry.$id), ["sort-1", "sort-2", "sort-3"]);
  const tiedValue = await request(
    "/v1/notifications?queries=" + encodeURIComponent('{"method":"orderDesc","attribute":"read"}'),
    { cookie: sorterCookie },
  );
  assert.deepEqual(tiedValue.body.notifications.map((entry) => entry.$id), ["sort-1", "sort-2", "sort-3"]);
  passed("pagination_tie_break");

  // 6. Logo headers and theme, then the tracking token semantics.
  const logo = await request("/v1/notifications/logos/appwrite?theme=dark", { key: null });
  assert.equal(logo.status, 200);
  assert.match(logo.headers.get("content-type"), /^image\/svg\+xml/);
  assert.equal(logo.headers.get("cache-control"), "no-store");
  assert.ok(logo.text.startsWith("<svg"));
  assert.ok(logo.text.includes("Appwrite"));
  assert.ok(logo.text.includes("#F5F5F7"));
  const invalidTheme = await request("/v1/notifications/logos/appwrite?theme=sepia", { key: null });
  assert.equal(invalidTheme.status, 400);
  assert.equal(invalidTheme.body.type, "general_argument_invalid");
  passed("logo_headers_and_theme");

  const token = trackingToken({
    messageId: "track-message",
    recipientHash: "track-recipient",
    channel: "console",
    projectId: project,
    projectInternalId: "1",
  });
  const tracked = await request("/v1/notifications/logos/appwrite?jwt=" + encodeURIComponent(token), { key: null });
  assert.equal(tracked.status, 200);
  const afterTracking = await request("/v1/notifications", { cookie: ownerCookie });
  const trackedRow = afterTracking.body.notifications.find((entry) => entry.$id === "owner-track");
  assert.equal(trackedRow.read, true);
  assert.ok(trackedRow.firstSeen);
  assert.ok(trackedRow.lastSeen);
  const firstSeen = trackedRow.firstSeen;
  await wait(1100);
  await request("/v1/notifications/logos/appwrite?jwt=" + encodeURIComponent(token), { key: null });
  const afterSecond = (await request("/v1/notifications", { cookie: ownerCookie })).body.notifications.find(
    (entry) => entry.$id === "owner-track",
  );
  assert.equal(afterSecond.firstSeen, firstSeen);
  assert.notEqual(afterSecond.lastSeen, trackedRow.lastSeen);
  const tampered = await request("/v1/notifications/logos/appwrite?jwt=tampered", { key: null });
  assert.equal(tampered.status, 200);
  passed("logo_tracking_claims");

  // 7. Usage events aggregate the pipeline table and the live request tables.
  const window = "startAt=2026-01-01T00:00:00.000Z&endAt=2026-01-01T03:00:00.000Z";
  const events = await request("/v1/usage/events?metrics[]=proof.events&interval=1h&orderDir=asc&" + window);
  assert.equal(events.status, 200);
  assert.equal(events.body.interval, "1h");
  assert.deepEqual(events.body.metrics[0].points, points([
    { value: 5, time: "2026-01-01T00:00:00.000+00:00" },
    { value: 5, time: "2026-01-01T02:00:00.000+00:00" },
  ]));
  const filtered = await request(
    "/v1/usage/events?metrics[]=proof.events&interval=1h&orderDir=asc&" +
      window +
      "&queries=" +
      encodeURIComponent('equal("resourceType", ["bucket"])'),
  );
  assert.equal(filtered.status, 200);
  assert.deepEqual(filtered.body.metrics[0].points, points([{ value: 5, time: "2026-01-01T02:00:00.000+00:00" }]));
  passed("usage_events_aggregation");

  const requests = await request(
    "/v1/usage/events?metrics[]=network.requests&metrics[]=sites.requests&metrics[]=executions&interval=1h&orderDir=asc&" +
      window,
  );
  assert.equal(requests.status, 200);
  assert.deepEqual(requests.body.metrics[0].points, points([{ value: 2, time: "2026-01-01T00:00:00.000+00:00" }]));
  assert.deepEqual(requests.body.metrics[1].points, points([{ value: 2, time: "2026-01-01T00:00:00.000+00:00" }]));
  assert.deepEqual(requests.body.metrics[2].points, points([{ value: 1, time: "2026-01-01T02:00:00.000+00:00" }]));
  const messages = await request("/v1/usage/events?metrics[]=messages.sent&interval=1h&orderDir=asc&" + window);
  assert.equal(messages.status, 200);
  assert.deepEqual(messages.body.metrics[0].points, points([{ value: 1, time: "2026-01-01T02:00:00.000+00:00" }]));
  passed("usage_request_and_message_producers");

  const empty = await request("/v1/usage/events?metrics[]=test.unknown.event&interval=1h&" + window);
  assert.equal(empty.status, 200);
  assert.deepEqual(empty.body.metrics[0].points, points([]));
  const emptyGauge = await request("/v1/usage/gauges?metrics[]=test.unknown.gauge&interval=1h&" + window);
  assert.equal(emptyGauge.status, 200);
  assert.deepEqual(emptyGauge.body.metrics[0].points, points([]));
  passed("usage_empty_series");

  // 8. Gauges keep the latest sample (`last`) or the peak (`max`).
  const last = await request("/v1/usage/gauges?metrics[]=proof.gauge&interval=1h&aggregate=last&orderDir=asc&" + window);
  assert.equal(last.status, 200);
  assert.deepEqual(last.body.metrics[0].points, points([
    { value: 30, time: "2026-01-01T00:00:00.000+00:00" },
    { value: 20, time: "2026-01-01T02:00:00.000+00:00" },
  ]));
  const max = await request("/v1/usage/gauges?metrics[]=proof.gauge&interval=1h&aggregate=max&orderDir=asc&" + window);
  assert.equal(max.status, 200);
  assert.deepEqual(
    max.body.metrics[0].points.map((point) => point.value),
    [30, 20],
  );
  const flat = await request("/v1/usage/gauges?metrics[]=proof.gauge&aggregate=last&" + window);
  assert.deepEqual(flat.body.metrics[0].points, points([{ value: 20, time: "2026-01-01T02:30:00.000+00:00" }]));
  passed("usage_gauges_last_and_max");

  // 9. `range` and `period` alias the explicit window and interval.
  const aliases = await request(
    "/v1/usage/events?metrics[]=proof.events&period=1h&range=4h&orderDir=asc&endAt=2026-01-01T04:00:00.000Z",
  );
  assert.equal(aliases.status, 200);
  assert.equal(aliases.body.interval, "1h");
  assert.deepEqual(aliases.body.metrics[0].points, points([
    { value: 5, time: "2026-01-01T00:00:00.000+00:00" },
    { value: 5, time: "2026-01-01T02:00:00.000+00:00" },
  ]));
  passed("usage_range_and_period_aliases");

  // 10. Real mutations write the bounded producers: a user and a stored file.
  const createdUser = await request("/v1/users", {
    method: "POST",
    body: {
      userId: "usage-live-user",
      email: "usage-live@example.test",
      password: "password123",
      name: "Usage Live User",
    },
  });
  assert.equal(createdUser.status, 201, createdUser.text ?? "");
  const createdBucket = await request("/v1/storage/buckets", {
    method: "POST",
    body: {
      bucketId: "usage-live",
      name: "Usage live bucket",
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions: [],
    },
  });
  assert.equal(createdBucket.status, 201, createdBucket.text ?? "");
  const uploaded = await upload("usage-live", Buffer.from("usage live storage\n"));
  assert.equal(uploaded.status, 201, JSON.stringify(uploaded.body));
  const liveStorage = 300 + uploaded.body.sizeActual;
  const recent =
    "startAt=" +
    encodeURIComponent(new Date(Date.now() - 900_000).toISOString()) +
    "&endAt=" +
    encodeURIComponent(new Date(Date.now() + 120_000).toISOString());
  const users = await request(`/v1/usage/gauges?metrics[]=users&${recent}`);
  assert.equal(users.status, 200);
  assert.equal(users.body.metrics[0].points.at(-1)?.value, 1);
  const storage = await request(`/v1/usage/gauges?metrics[]=files.storage&${recent}`);
  assert.equal(storage.status, 200);
  assert.equal(storage.body.metrics[0].points.at(-1)?.value, liveStorage);
  const storageAlias = await request(`/v1/usage/gauges?metrics[]=storage&${recent}`);
  assert.equal(storageAlias.body.metrics[0].points.at(-1)?.value, liveStorage);
  const oldStorage = await request("/v1/usage/gauges?metrics[]=files.storage&" + window);
  assert.deepEqual(oldStorage.body.metrics[0].points, points([]));
  passed("usage_mutation_producers");

  // 11. Scopes and validation answer the reference errors.
  const noScope = await request("/v1/usage/events?metrics[]=proof.events", { key: readOnlyKey });
  assert.equal(noScope.status, 401);
  assert.equal(noScope.body.type, "general_unauthorized_scope");
  const unsupported = await request(
    "/v1/usage/events?metrics[]=network.requests&queries=" + encodeURIComponent('equal("osVersion", ["15"])'),
  );
  assert.equal(unsupported.status, 400);
  assert.equal(unsupported.body.type, "general_query_invalid");
  const structural = await request(
    "/v1/usage/events?metrics[]=network.requests&queries=" + encodeURIComponent('{"method":"limit","values":[10]}'),
  );
  assert.equal(structural.status, 400);
  assert.equal(structural.body.type, "general_query_invalid");
  const realtime = await request("/v1/usage/events?metrics[]=realtime.connections");
  assert.equal(realtime.status, 400);
  assert.equal(realtime.body.type, "general_argument_invalid");
  passed("usage_scope_and_validation");
} finally {
  await runtime.dispose();
}

const disabled = await boot({ _APP_USAGE_STATS: "disabled" });
runtime = disabled.runtime;
try {
  const request = client(runtime);
  const events = await request("/v1/usage/events?metrics[]=proof.events");
  const gauges = await request("/v1/usage/gauges?metrics[]=proof.gauge");
  assert.equal(events.status, 403);
  assert.equal(events.body.type, "general_usage_disabled");
  assert.equal(gauges.status, 403);
  assert.equal(gauges.body.type, "general_usage_disabled");
  passed("usage_disabled");
  process.stdout.write(
    JSON.stringify({ suite: "notifications-usage-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}