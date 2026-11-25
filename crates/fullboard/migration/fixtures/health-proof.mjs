// Health routes proof.
//
// Exercises every `/v1/health/*` route added on top of HTTP, version, database
// and storage: time, cache, pubsub, certificate, anti-virus, usage, stats,
// storage/local, queue/videos, queue/failed/:name and geo.
//
// Run after building the Worker and applying the migrations in a fresh local
// state (see the RFC "campagne finale"):
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-health-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-health-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/health-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-health-state/v3
//
// The proof seeds one project with a key holding `health.read`, users, a record,
// a stored file, one failed messaging delivery plan, and two console users: one
// owner and one plain member. It then boots the Worker three times on the same
// state: once as the real deployment (antivirus disabled, no certificate, no
// geo endpoint), once with a configured certificate, a loopback geo service and
// a queue threshold of one, and once with an expired certificate and antivirus
// enabled.
//
// The instance-wide `usage` and `stats` aggregates are readable only by the
// console owner; the project key, an anonymous caller and the plain console
// member are denied with `general_unauthorized_scope` (`root`).

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node health-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "health-proof";
const key = "standard_synthetic_health_proof";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "health-proof:" + scenario, status: "passed" });

function options(bindings, outboundService) {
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
    queueProducers: { EVENTS: "health-proof-events" },
    queueConsumers: { "health-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", APP_STORAGE_ANTIVIRUS: "disabled", ...bindings },
    ...(outboundService ? { outboundService } : {}),
  });
}

async function boot(bindings, outboundService) {
  const runtime = new Miniflare(options(bindings, outboundService));
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

function client(runtime) {
  return async function request(path, { keyed = true, project: requested = project, cookie, headers = {} } = {}) {
    const merged = { "x-appwrite-project": requested, ...headers };
    if (keyed) {
      merged["x-appwrite-key"] = key;
    }
    if (cookie) {
      merged.cookie = cookie;
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, { method: "GET", headers: merged });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
}

// A console session credential is the base64 `{id,secret}` pair the SDKs send
// in the `a_session_console` cookie; the row stores the SHA-256 of the secret.
function consoleCookie(user, secret) {
  return "a_session_console=" + Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

const consoleAdmin = { user: "health-console-admin", secret: "synthetic-health-console-admin", roles: '["owner"]' };
const consoleMember = { user: "health-console-member", secret: "synthetic-health-console-member", roles: '["member"]' };

// Mirrors Appwrite\Storage\Bytes::human.
function human(bytes) {
  const units = ["B", "kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"];
  const factor = Math.min(Math.floor((String(bytes).length - 1) / 3), units.length - 1);
  return (bytes / 1000 ** factor).toFixed(2) + units[factor];
}

async function seed(db) {
  const digest = createHash("sha256").update(key).digest("hex");
  const now = Date.now();
  const consoleSeed = [consoleAdmin, consoleMember].flatMap((entry) => [
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES('console',?,1,0,1,'{}',?)",
      )
      .bind(entry.user, JSON.stringify({ name: entry.user })),
    db
      .prepare(
        "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at," +
          "invited_at,joined_at) VALUES('console',?,'health-console-team',?,?,1,?,?,?,?)",
      )
      .bind("membership-" + entry.user, entry.user, entry.roles, stamp, stamp, stamp, stamp),
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) " +
          "VALUES('console',?,?,?,?,?,1)",
      )
      .bind(
        entry.user,
        "session-" + entry.user,
        createHash("sha256").update(entry.secret).digest("hex"),
        now,
        now + 86_400_000,
      ),
  ]);
  await db.batch([
    // Re-runnable: the seed project cascades to every row below.
    db.prepare("DELETE FROM platform_projects WHERE id = ?").bind(project),
    db
      .prepare("DELETE FROM platform_users WHERE project_id='console' AND id IN (?1,?2)")
      .bind(consoleAdmin.user, consoleMember.user),
    db.prepare("DELETE FROM platform_teams WHERE project_id='console' AND id='health-console-team'"),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest, '["health.read"]'),
    db
      .prepare(
        "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) " +
          "VALUES('console','health-console-team','Health Console Team',?,?)",
      )
      .bind(stamp, stamp),
    ...consoleSeed,
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(project, "health-user-a", JSON.stringify({ name: "Health User A" })),
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(project, "health-user-b", JSON.stringify({ name: "Health User B" })),
    db
      .prepare("INSERT INTO platform_database_catalog(project_id,id,type,response) VALUES(?,?,?,?)")
      .bind(project, "health-db", "legacy", "{}"),
    db
      .prepare("INSERT INTO platform_collection_catalog(project_id,database_id,id,response) VALUES(?,?,?,?)")
      .bind(project, "health-db", "health-items", "{}"),
    db
      .prepare("INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response) VALUES(?,?,?,?,?)")
      .bind(project, "health-db", "health-items", "health-record", "{}"),
    db
      .prepare("INSERT INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,?,?,?)")
      .bind(project, "health-bucket", "health-generation", "{}"),
    db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state," +
          "reserved_until_ms,response) VALUES(?,?,?,?,?,'ready',0,?)",
      )
      .bind(project, "health-bucket", "health-generation", "health-file", "health/health-file", JSON.stringify({ sizeActual: 4096 })),
    db
      .prepare(
        "INSERT INTO platform_messaging_messages(project_id,id,sequence,created_at,updated_at,provider_type,status,data) " +
          "VALUES(?,?,1,?,?,'email','failed',?)",
      )
      .bind(project, "health-message", stamp, stamp, JSON.stringify({ subject: "Health" })),
    db
      .prepare(
        "INSERT INTO platform_messaging_delivery_plans(project_id,message_id,message_sequence,phase,touched_at_ms) " +
          "VALUES(?,?,1,'failed',0)",
      )
      .bind(project, "health-message"),
  ]);
}

const base = await boot({});
let runtime = base.runtime;
try {
  await seed(base.db);
  const request = client(runtime);

  // The version route is public; every other health route needs a project key
  // holding health.read (any key is accepted), so an anonymous call is denied.
  const version = await request("/v1/health/version", { keyed: false });
  assert.equal(version.status, 200);
  assert.match(version.body.version, /^\d+\.\d+\.\d+$/);

  const anonymous = await request("/v1/health", { keyed: false });
  assert.equal(anonymous.status, 401);
  assert.equal(anonymous.body.type, "general_unauthorized_scope");
  assert.match(anonymous.body.message, /health\.read/);
  passed("auth_denial_without_key");

  // The time probe carries the same `health.read` gate as the other routes.
  const anonymousTime = await request("/v1/health/time", { keyed: false });
  assert.equal(anonymousTime.status, 401);
  assert.equal(anonymousTime.body.type, "general_unauthorized_scope");
  assert.match(anonymousTime.body.message, /health\.read/);
  passed("time_auth_denial");

  const http = await request("/v1/health");
  assert.equal(http.status, 200);
  assert.deepEqual(http.body, { name: "http", status: "pass", ping: 0 });

  // Time: the runtime clock (`worker::Date::now()`) is the only source, so both
  // readings are the same unix-second value and the reported gap is zero.
  const time = await request("/v1/health/time");
  assert.equal(time.status, 200);
  assert.deepEqual(Object.keys(time.body).sort(), ["diff", "localTime", "remoteTime"]);
  assert.ok(Number.isInteger(time.body.remoteTime));
  assert.ok(Number.isInteger(time.body.localTime));
  assert.equal(time.body.remoteTime, time.body.localTime);
  assert.equal(time.body.diff, 0);
  assert.ok(Math.abs(time.body.localTime - Math.floor(Date.now() / 1000)) < 120);
  passed("time_shape");

  // Two calls on the same isolate never go backwards, and the second reading
  // stays unix seconds rather than milliseconds.
  const laterTime = await request("/v1/health/time");
  assert.equal(laterTime.status, 200);
  assert.ok(laterTime.body.localTime >= time.body.localTime);
  assert.equal(laterTime.body.remoteTime, laterTime.body.localTime);
  assert.ok(Math.abs(laterTime.body.localTime - Math.floor(Date.now() / 1000)) < 120);
  passed("time_monotonic");

  // Cache: a real write/read/delete through platform_list_cache, then the probe
  // row is gone.
  const cache = await request("/v1/health/cache");
  assert.equal(cache.status, 200);
  assert.equal(cache.body.total, 1);
  assert.equal(cache.body.statuses[0].name, "Cache");
  assert.equal(cache.body.statuses[0].status, "pass");
  assert.ok(Number.isInteger(cache.body.statuses[0].ping) && cache.body.statuses[0].ping >= 0);
  const leftovers = await base.db
    .prepare("SELECT count(*) AS total FROM platform_list_cache")
    .first();
  assert.equal(leftovers.total, 0, "cache probe removes its row");
  passed("cache_round_trip");

  // Pubsub: the pulse reaches the realtime Durable Object of the console project.
  const pubsub = await request("/v1/health/pubsub");
  assert.equal(pubsub.status, 200);
  assert.equal(pubsub.body.statuses[0].name, "PubSub (realtime)");
  assert.equal(pubsub.body.statuses[0].status, "pass");
  assert.ok(Number.isInteger(pubsub.body.statuses[0].ping));
  passed("pubsub_durable_object");

  // Antivirus: no service in this deployment, the reference disabled shape.
  const antivirus = await request("/v1/health/anti-virus");
  assert.equal(antivirus.status, 200);
  assert.deepEqual(antivirus.body, { status: "disabled", version: "" });
  passed("antivirus_disabled");

  // The instance-wide aggregates are operator data: a project key holding
  // health.read, an anonymous caller and a plain console member are all denied,
  // while a console owner/admin/developer passes.
  const adminCookie = consoleCookie(consoleAdmin.user, consoleAdmin.secret);
  const memberCookie = consoleCookie(consoleMember.user, consoleMember.secret);
  for (const path of ["/v1/health/usage", "/v1/health/stats"]) {
    const endpoint = path.endsWith("/usage") ? "usage" : "stats";

    const projectKey = await request(path);
    assert.equal(projectKey.status, 401, path + " project key: " + JSON.stringify(projectKey.body));
    assert.equal(projectKey.body.type, "general_unauthorized_scope");
    assert.match(projectKey.body.message, /root/);
    passed(endpoint + "_project_key_denied");

    const anonymous = await request(path, { keyed: false });
    assert.equal(anonymous.status, 401, path + " anonymous: " + JSON.stringify(anonymous.body));
    assert.equal(anonymous.body.type, "general_unauthorized_scope");
    passed(endpoint + "_anonymous_denied");

    const member = await request(path, { keyed: false, project: "console", cookie: memberCookie });
    assert.equal(member.status, 401, path + " console member: " + JSON.stringify(member.body));
    assert.equal(member.body.type, "general_unauthorized_scope");
    passed(endpoint + "_console_member_denied");
  }

  // Usage: one aggregate read over projects, users, records and stored files.
  const usage = await request("/v1/health/usage", { keyed: false, project: "console", cookie: adminCookie });
  assert.equal(usage.status, 200);
  assert.equal(usage.body.total, 1);
  assert.equal(usage.body.statuses[0].name, "Usage.D1");
  assert.equal(usage.body.statuses[0].status, "pass");
  assert.ok(Number.isInteger(usage.body.statuses[0].ping));
  passed("usage_d1_aggregate");

  // Stats: real stored-file payload and D1 payload, no invented capacity. The
  // console's `mode=admin` query is accepted on the console session.
  const stats = await request("/v1/health/stats?mode=admin", {
    keyed: false,
    project: "console",
    cookie: adminCookie,
  });
  assert.equal(stats.status, 200);
  assert.equal(stats.body.storage.used, human(4096));
  assert.match(stats.body.storage.partitionTotal, /^\d+\.\d{2}(B|kB|MB|GB)$/);
  assert.notEqual(stats.body.storage.partitionTotal, "0.00B");
  assert.equal(stats.body.storage.partitionFree, "");
  assert.equal(stats.body.cache.memory_used_human, human(stats.body.cache.memory_used));
  for (const counter of ["uptime", "clients", "hits", "misses", "memory_used", "memory_used_peak"]) {
    assert.ok(Number.isInteger(stats.body.cache[counter]), "cache." + counter + " is an integer");
  }
  passed("stats_d1_aggregate");

  // Storage local: the same R2 round-trip through every local bucket.
  const localStorage = await request("/v1/health/storage/local");
  assert.equal(localStorage.status, 200);
  assert.equal(localStorage.body.status, "pass");
  assert.ok(Number.isInteger(localStorage.body.ping) && localStorage.body.ping >= 0);
  passed("storage_local");

  // The unchanged storage route keeps the shared probe.
  const storage = await request("/v1/health/storage");
  assert.equal(storage.status, 200);
  assert.equal(storage.body.status, "pass");

  for (const bucket of ["FILES", "FUNCTIONS", "SITES", "BUILDS"]) {
    const objects = await (await runtime.getR2Bucket(bucket)).list({ prefix: ".fullboard/health/" });
    assert.equal(objects.objects.length, 0, bucket + " keeps no probe object");
  }

  // Queue: no videos queue exists, the messaging queue reports its real failed
  // delivery plans, and an unknown name is rejected like the reference whitelist.
  const videos = await request("/v1/health/queue/videos");
  assert.equal(videos.status, 200);
  assert.deepEqual(videos.body, { size: 0 });

  const failed = await request("/v1/health/queue/failed/v1-messaging");
  assert.equal(failed.status, 200);
  assert.deepEqual(failed.body, { size: 1 });

  const empty = await request("/v1/health/queue/failed/v1-videos");
  assert.equal(empty.status, 200);
  assert.deepEqual(empty.body, { size: 0 });

  const unknown = await request("/v1/health/queue/failed/v1-events");
  assert.equal(unknown.status, 400);
  assert.equal(unknown.body.type, "general_argument_invalid");
  passed("queue_failed");

  // Certificate and geo: the real deployment has neither configured.
  const certificate = await request("/v1/health/certificate");
  assert.equal(certificate.status, 404);
  assert.equal(certificate.body.type, "health_invalid_host");
  assert.match(certificate.body.message, /Failed to connect to host/);

  const geo = await request("/v1/health/geo");
  assert.equal(geo.status, 500);
  assert.equal(geo.body.type, "general_server_error");
  assert.equal(geo.body.message, "Geo service is not configured");
  passed("certificate_and_geo_unconfigured");
} finally {
  await runtime.dispose();
}

// Configured deployment: certificate metadata, a loopback geo service and a
// queue threshold of one failed job. The seeded state is reused.
const configured = await boot(
  {
    APP_CERTIFICATE_SUBJECT: "health.example.com",
    APP_CERTIFICATE_VALID_FROM: "1704067200",
    APP_CERTIFICATE_VALID_TO: String(Math.floor(Date.now() / 1000) + 3600),
    APP_CERTIFICATE_ISSUER: "Fullboard Test CA",
    APP_CERTIFICATE_SIGNATURE_TYPE: "RSA-SHA256",
    APP_GEO_ENDPOINT: "https://geo.internal/",
    APP_HEALTH_QUEUE_THRESHOLD: "1",
  },
  (request) => {
    const url = new URL(request.url);
    if (url.hostname === "geo.internal" && url.pathname === "/health") {
      return new Response("ok", { status: 200 });
    }
    return new Response("Outbound traffic disabled", { status: 503 });
  },
);
runtime = configured.runtime;
try {
  const request = client(runtime);

  const certificate = await request("/v1/health/certificate");
  assert.equal(certificate.status, 200);
  assert.equal(certificate.body.name, "/CN=health.example.com");
  assert.equal(certificate.body.subjectSN, "health.example.com");
  assert.equal(certificate.body.issuerOrganisation, "Fullboard Test CA");
  assert.equal(certificate.body.signatureTypeSN, "RSA-SHA256");
  assert.equal(certificate.body.validFrom, 1704067200);
  assert.ok(certificate.body.validTo > certificate.body.validFrom);
  assert.ok(Number.isInteger(certificate.body.validTo));
  passed("certificate_configured");

  const geo = await request("/v1/health/geo");
  assert.equal(geo.status, 200);
  assert.equal(geo.body.name, "geo");
  assert.equal(geo.body.status, "pass");
  assert.ok(Number.isInteger(geo.body.ping));
  passed("geo_configured");

  // The failed queue crosses the deployment threshold, exactly like the
  // reference's `health_queue_size_exceeded`.
  const threshold = await request("/v1/health/queue/failed/v1-messaging");
  assert.equal(threshold.status, 503);
  assert.equal(threshold.body.type, "health_queue_size_exceeded");
  assert.match(threshold.body.message, /Current value is 1 and threshold is 1/);
  passed("queue_threshold_exceeded");
} finally {
  await runtime.dispose();
}

// Expired certificate and enabled antivirus without a service: both report the
// reference failure shapes instead of a passing probe.
const failures = await boot({
  APP_STORAGE_ANTIVIRUS: "enabled",
  APP_CERTIFICATE_SUBJECT: "health.example.com",
  APP_CERTIFICATE_VALID_TO: "1700000000",
});
runtime = failures.runtime;
try {
  const request = client(runtime);

  const expired = await request("/v1/health/certificate");
  assert.equal(expired.status, 404);
  assert.equal(expired.body.type, "health_certificate_expired");
  passed("certificate_expired");

  const antivirus = await request("/v1/health/anti-virus");
  assert.equal(antivirus.status, 500);
  assert.equal(antivirus.body.type, "general_server_error");
  assert.equal(antivirus.body.message, "Antivirus is not available");
  passed("antivirus_unavailable");

  process.stdout.write(
    JSON.stringify({ suite: "health-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}