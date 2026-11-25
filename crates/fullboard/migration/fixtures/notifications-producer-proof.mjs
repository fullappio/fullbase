// Notifications producer proof.
//
// Exercises the local console-notification producer against real Worker
// events: a deployment outbox row and a monitor alert row must create exactly
// one notification per confirmed console member, a replayed outbox row and a
// cursor replay must not duplicate it, a second project must stay isolated,
// and the stored permission shape must let the recipient read and mark it
// read through `/v1/notifications`.
//
// Run after building the Worker and applying the migrations in a fresh local
// state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-notifications-producer-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-notifications-producer-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/notifications-producer-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-notifications-producer-state/v3

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node notifications-producer-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const consoleProject = "console";
const project = "notifications-producer";
const otherProject = "notifications-producer-other";
const team = "producer-team";
const otherTeam = "producer-other-team";
const owner = "producer-owner";
const teammate = "producer-teammate";
const otherOwner = "producer-other-owner";
const outsider = "producer-outsider";
const stamp = "2026-01-01T00:00:00.000+00:00";
const resolvedStamp = "2026-01-02T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "notifications-producer-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "notifications-producer-events" },
    queueConsumers: { "notifications-producer-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-notifications-producer-key",
    },
  });
}

async function boot() {
  const runtime = new Miniflare(options());
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

const digest = (value) => createHash("sha256").update(value).digest("hex");

function sessionCookie(user, session) {
  const credential = Buffer.from(JSON.stringify({ id: user, secret: session })).toString("base64");
  return "a_session_console=" + encodeURIComponent(credential);
}

async function seed(db) {
  const sessions = {
    [owner]: "producer-owner-session",
    [teammate]: "producer-teammate-session",
    [otherOwner]: "producer-other-owner-session",
    [outsider]: "producer-outsider-session",
  };
  const user = (id) =>
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) " +
          "VALUES('console',?,1,0,1,'{}',?,?)",
      )
      .bind(id, JSON.stringify({ name: id, email: `${id}@example.test` }), `${id}@example.test`);
  const session = (id) =>
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) " +
          "VALUES('console',?,?,?,?,?,1)",
      )
      .bind(id, id + "-session", digest(sessions[id]), Date.now(), Date.now() + 86_400_000);
  const membership = (teamId, userId, role) =>
    db
      .prepare(
        "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) " +
          "VALUES('console',?,?,?,?,1,?,?,?)",
      )
      .bind(`${teamId}-${userId}`, teamId, userId, JSON.stringify([role]), stamp, stamp, stamp);

  await db.batch([
    // Console users and sessions.
    ...Object.keys(sessions).map(user),
    ...Object.keys(sessions).map(session),
    // The project's organization, plus the organization of a second project.
    db
      .prepare(
        "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) " +
          "VALUES('console',?,'Producer Team',?,?,1)",
      )
      .bind(team, stamp, stamp),
    db
      .prepare(
        "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) " +
          "VALUES('console',?,'Other Team',?,?,2)",
      )
      .bind(otherTeam, stamp, stamp),
    membership(team, owner, "owner"),
    membership(team, teammate, "developer"),
    membership(otherTeam, otherOwner, "owner"),
    // The console metadata names the organization each project belongs to.
    db
      .prepare("INSERT INTO platform_projects(id,display_name,project_metadata) VALUES(?,?,?)")
      .bind(
        project,
        "Producer Project",
        JSON.stringify({ teamId: team, teamInternalId: "1", sourceSequence: "7" }),
      ),
    db
      .prepare("INSERT INTO platform_projects(id,display_name,project_metadata) VALUES(?,?,?)")
      .bind(
        otherProject,
        "Other Project",
        JSON.stringify({ teamId: otherTeam, teamInternalId: "2", sourceSequence: "9" }),
      ),
  ]);

  // The deployment build writes one outbox row per finished deployment. A
  // replay writes the same event again; both must produce one notification.
  const deployment = (deploymentId, status, projectId) =>
    db
      .prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) " +
          "VALUES(?,?,'functions.fn-a.deployments.'||?||'.update','deployment.update','functions/fn-a',?,?)",
      )
      .bind(
        projectId,
        owner,
        deploymentId,
        JSON.stringify({
          $id: deploymentId,
          resourceType: "functions",
          resourceId: "fn-a",
          status,
          providerBranch: "main",
          // A build log is never copied into a notification.
          buildLogs: "\nSECRET_BUILD_LOG\n",
        }),
        stamp,
      );
  await db.batch([
    deployment("dep-1", "ready", project),
    deployment("dep-1", "ready", project),
  ]);

  // Monitor evaluation writes the alert row when a threshold fires.
  await db
    .prepare(
      "INSERT INTO platform_monitor_alerts(project_id,id,monitor_id,name,status,type,resource_type,resource_id," +
        "metric,comparator,threshold,value,peak,notifications,rules,severity,created_at,updated_at) " +
        "VALUES(?,'alert-1','monitor-1','CPU usage','firing','usage','project',?,'usage.cpu','greaterThan',80,92,92,0,'[]','warning',?,?)",
    )
    .bind(project, project, stamp, stamp)
    .run();

  return sessions;
}

function client(runtime) {
  return async function request(path, { cookie, method = "GET", body } = {}) {
    const headers = {};
    if (cookie) {
      headers["x-appwrite-project"] = consoleProject;
      headers.cookie = cookie;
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
    return { status: response.status, body: json && text ? JSON.parse(text) : text || null };
  };
}

async function rows(db, sql, ...values) {
  const statement = values.length ? db.prepare(sql).bind(...values) : db.prepare(sql);
  return (await statement.all()).results ?? [];
}

const base = await boot();
const { runtime, db } = base;
try {
  const sessions = await seed(db);
  const request = client(runtime);
  const ownerCookie = sessionCookie(owner, sessions[owner]);
  const teammateCookie = sessionCookie(teammate, sessions[teammate]);
  const otherCookie = sessionCookie(otherOwner, sessions[otherOwner]);
  const outsiderCookie = sessionCookie(outsider, sessions[outsider]);

  // 1. The deployment event and the alert event each create one notification
  //    for every confirmed member, and the replayed outbox row does not add a
  //    second one. The outsider belongs to neither organization.
  const ownerList = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(ownerList.status, 200);
  assert.equal(ownerList.body.total, 2);
  const deploymentNotice = ownerList.body.notifications.find((entry) => entry.title === "Deployment succeeded");
  const alertNotice = ownerList.body.notifications.find((entry) => entry.title.startsWith("[Firing]"));
  assert.ok(deploymentNotice, "a ready deployment must create a notification");
  assert.ok(alertNotice, "a firing alert must create a notification");
  assert.equal(deploymentNotice.type, "success");
  assert.equal(deploymentNotice.projectId, project);
  assert.equal(deploymentNotice.channel, "console");
  assert.equal(deploymentNotice.read, false);
  assert.match(deploymentNotice.body, /Deployment dep-1/);
  assert.doesNotMatch(deploymentNotice.body, /SECRET_BUILD_LOG/);
  assert.equal(alertNotice.type, "warning");
  assert.equal(alertNotice.projectId, project);
  assert.match(alertNotice.title, /CPU usage/);
  passed("deployment_and_alert_create_one_each");

  const teammateList = await request("/v1/notifications", { cookie: teammateCookie });
  assert.equal(teammateList.body.total, 2, "each confirmed member receives the event once");
  const outsiderList = await request("/v1/notifications", { cookie: outsiderCookie });
  assert.equal(outsiderList.body.total, 0, "a user outside the organization receives nothing");
  passed("audience_is_confirmed_organization_members");

  // 2. The stored rows carry the reference permission shape and only the
  //    recipient's own user roles.
  const stored = await rows(
    db,
    "SELECT title,target_project_id,target_project_sequence,resource_type,resource_id,resource_internal_id," +
      "parent_resource_type,parent_resource_id,team_id,message_id,permissions,body FROM platform_notifications " +
      "ORDER BY sequence",
  );
  assert.equal(stored.length, 4, "two events for two members");
  for (const row of stored) {
    assert.equal(row.resource_type, "users");
    assert.equal(row.parent_resource_type, "projects");
    assert.equal(row.parent_resource_id, row.target_project_id);
    assert.equal(row.target_project_sequence, "7");
    assert.equal(row.team_id, team);
    assert.deepEqual(JSON.parse(row.permissions), [
      `read("user:${row.resource_id}")`,
      `update("user:${row.resource_id}")`,
      `delete("user:${row.resource_id}")`,
    ]);
    assert.equal(row.message_id.length, 32);
  }
  assert.equal(stored.filter((row) => row.title === "Deployment succeeded").length, 2);
  assert.equal(stored.filter((row) => row.title.startsWith("[Firing]")).length, 2);
  passed("permission_shape_and_dedupe_key");

  // 3. Read and update go through the API for the recipient, and a stranger
  //    cannot read or mark the notification.
  const single = await request(`/v1/notifications/${deploymentNotice.$id}`, { cookie: ownerCookie });
  assert.equal(single.status, 200);
  assert.equal(single.body.$id, deploymentNotice.$id);
  assert.equal(single.body.read, false);
  const denied = await request(`/v1/notifications/${deploymentNotice.$id}`, {
    cookie: outsiderCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(denied.status, 401);
  const hidden = await request(`/v1/notifications/${deploymentNotice.$id}`, { cookie: outsiderCookie });
  assert.equal(hidden.status, 404);
  const updated = await request(`/v1/notifications/${deploymentNotice.$id}`, {
    cookie: ownerCookie,
    method: "PATCH",
    body: { read: true },
  });
  assert.equal(updated.status, 200);
  assert.equal(updated.body.read, true);
  const unread = await request(
    "/v1/notifications?queries=" +
      encodeURIComponent(JSON.stringify({ method: "equal", attribute: "read", values: [false] })),
    { cookie: ownerCookie },
  );
  assert.equal(unread.status, 200);
  assert.deepEqual(
    unread.body.notifications.map((entry) => entry.$id),
    [alertNotice.$id],
    "the deployment is read; only the alert stays unread",
  );
  passed("read_and_update_via_api");

  // 4. A resolution is a distinct transition, so it adds a resolved
  //    notification without replacing the firing one.
  await db
    .prepare(
      "UPDATE platform_monitor_alerts SET status='resolved',resolved_at=?,updated_at=? " +
        "WHERE project_id=? AND id='alert-1'",
    )
    .bind(resolvedStamp, resolvedStamp, project)
    .run();
  const resolvedList = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(resolvedList.body.total, 3);
  assert.ok(
    resolvedList.body.notifications.some((entry) => entry.title === "[Resolved] CPU usage · Producer Project"),
    "the resolution must create its own notification",
  );
  assert.ok(
    resolvedList.body.notifications.some((entry) => entry.title.startsWith("[Firing]")),
    "the firing notification must stay",
  );
  passed("alert_resolution_is_a_new_transition");

  // 5. The same outbox shape in another project must reach only its own
  //    organization.
  await db
    .prepare(
      "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) " +
        "VALUES(?,?,'sites.site-a.deployments.dep-other.update','deployment.update','sites/site-a',?,?)",
    )
    .bind(
      otherProject,
      otherOwner,
      JSON.stringify({
        $id: "dep-other",
        resourceType: "sites",
        resourceId: "site-a",
        status: "failed",
      }),
      stamp,
    )
    .run();
  const otherList = await request("/v1/notifications", { cookie: otherCookie });
  assert.equal(otherList.status, 200);
  assert.equal(otherList.body.total, 1);
  assert.equal(otherList.body.notifications[0].title, "Deployment failed");
  assert.equal(otherList.body.notifications[0].projectId, otherProject);
  assert.match(otherList.body.notifications[0].body, /Other Project/);
  const ownerAfterOther = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(ownerAfterOther.body.total, 3, "another project's event must not leak into this feed");
  assert.ok(ownerAfterOther.body.notifications.every((entry) => entry.projectId === project));
  const otherAfterOwner = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(otherAfterOwner.body.total, 3);
  const deniedOther = await request(`/v1/notifications/${otherList.body.notifications[0].$id}`, {
    cookie: ownerCookie,
  });
  assert.equal(deniedOther.status, 404, "a recipient of one project cannot read another project's notification");
  passed("cross_project_isolation");

  // 6. Replaying every source row from an empty cursor must not duplicate any
  //    notification. The cursor is the only thing reset; the rows stay.
  await db
    .prepare("UPDATE platform_worker_jobs SET cursor='' WHERE name IN ('notifications.outbox','notifications.alerts')")
    .run();
  const replayOwner = await request("/v1/notifications", { cookie: ownerCookie });
  assert.equal(replayOwner.body.total, 3);
  const replayOther = await request("/v1/notifications", { cookie: otherCookie });
  assert.equal(replayOther.body.total, 1);
  const replayStored = await rows(
    db,
    "SELECT title,count(*) AS total FROM platform_notifications GROUP BY title ORDER BY title",
  );
  const replayCounts = Object.fromEntries(replayStored.map((row) => [row.title, Number(row.total)]));
  assert.deepEqual(replayCounts, {
    "[Firing] CPU usage · Producer Project": 2,
    "[Resolved] CPU usage · Producer Project": 2,
    "Deployment failed": 1,
    "Deployment succeeded": 2,
  });
  passed("replay_is_idempotent");

  const cursors = await rows(
    db,
    "SELECT name,cursor FROM platform_worker_jobs WHERE name IN ('notifications.outbox','notifications.alerts') ORDER BY name",
  );
  assert.equal(cursors.length, 2);
  assert.ok(cursors.every((row) => row.cursor !== ""), "both producers must persist a resumable cursor");
} finally {
  await runtime.dispose();
}

console.log(JSON.stringify({ scenarios, passed: scenarios.length }, null, 2));