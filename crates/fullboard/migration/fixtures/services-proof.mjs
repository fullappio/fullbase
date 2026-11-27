// Usage: node crates/fullboard/migration/fixtures/services-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database, imports the
// services JSONL fixtures through the real importer commands, and checks the
// rows, JSON payloads, sequence watermarks, idempotent re-import, foreign-key
// rejection and sealed-secret handling.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createCipheriv } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node services-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}

const project = "parity-services";
const other = "parity-services-other";
const stamp = "2026-04-01T00:00:00.000+00:00";
const stampMs = Date.parse(stamp);
db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(other);
for (const userId of ["services-user", "services-user-2"]) {
  db.prepare(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES(?,?,1,0,1,'{}')",
  ).run(project, userId);
}
db.prepare(
  "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,'Services team',?,?)",
).run(project, "services-team", stamp, stamp);

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

const importFile = (mode, file) =>
  execFileSync(importer, [mode], { input: readFileSync(resolve(here, file)) }).toString();
const importText = (mode, text, env) =>
  execFileSync(importer, [mode], { input: text, env: { ...process.env, ...env } }).toString();
const count = (table, projectId) =>
  projectId
    ? db.prepare(`SELECT count(*) AS total FROM ${table} WHERE project_id=?`).get(projectId).total
    : db.prepare(`SELECT count(*) AS total FROM ${table}`).get().total;
const row = (table, projectId, id) =>
  db.prepare(`SELECT * FROM ${table} WHERE project_id=? AND id=?`).get(projectId, id);

for (const [mode, file] of [
  ["users-sql", "services-users.jsonl"],
  ["webhooks-sql", "services-webhooks.jsonl"],
  ["videos-sql", "services-videos.jsonl"],
  ["migrations-sql", "services-migrations.jsonl"],
  ["reviews-sql", "services-reviews.jsonl"],
  ["notifications-sql", "services-notifications.jsonl"],
  ["usage-sql", "services-usage.jsonl"],
  ["alerts-sql", "services-alerts.jsonl"],
  ["schedules-sql", "services-schedules.jsonl"],
  ["avatars-sql", "services-avatars.jsonl"],
  ["vcs-sql", "services-vcs.jsonl"],
]) {
  db.exec(importFile(mode, file));
}
pass("all service importers apply");

// 1. Webhooks keep tenant, sequence, JSON events and sealed envelopes.
assert.equal(count("platform_webhooks"), 2);
const webhook = row("platform_webhooks", project, "webhook-a");
assert.equal(webhook.sequence, 11);
assert.equal(webhook.name, "Billing");
assert.equal(webhook.description, "Billing events");
assert.equal(webhook.created_at_ms, stampMs);
assert.deepEqual(JSON.parse(webhook.events), ["users.*.create", "databases.*.documents.*.create"]);
assert.deepEqual(JSON.parse(webhook.secret), {
  data: "c2VhbGVkLXNlY3JldA==",
  nonce: "c2VhbGVkLW5vbmNl",
  version: 1,
});
assert.deepEqual(JSON.parse(webhook.http_pass), {
  data: "c2VhbGVkLXBhc3N3b3Jk",
  nonce: "c2VhbGVkLW5vbmNl",
  version: 1,
});
assert.equal(webhook.enabled, 1);
assert.equal(webhook.tls, 0);
assert.equal(row("platform_webhooks", other, "webhook-a").secret, "sealed:unavailable");
pass("webhooks import, tenant isolation and sealed secrets");

// 2. Videos keep the source order, flat filters, JSON response and children.
assert.equal(count("platform_video_profiles", project), 1);
assert.equal(count("platform_videos", project), 1);
assert.equal(count("platform_videos", other), 1);
const video = row("platform_videos", project, "video-a");
assert.equal(video.sequence, 21);
assert.equal(video.revision, 3);
assert.equal(video.timeline_status, "ready");
assert.equal(video.created_at_ms, Date.parse("2026-04-01T01:00:00.000+00:00"));
const videoResponse = JSON.parse(video.response);
assert.equal(videoResponse.$id, "video-a");
assert.deepEqual(videoResponse.$permissions, ['read("any")', 'update("user:owner")']);
assert.equal(videoResponse.$sequence, undefined);
assert.equal(videoResponse.$revision, undefined);
assert.equal(videoResponse.timelineStatus, "ready");
assert.deepEqual(
  db.prepare("SELECT id,sequence FROM platform_video_renditions WHERE project_id=? ORDER BY sequence").all(project)
    .map((entry) => [entry.id, entry.sequence]),
  [["rendition-a", 31]],
);
assert.deepEqual(JSON.parse(row("platform_video_renditions", project, "rendition-a").metadata), { segment: "6" });
assert.deepEqual(
  db.prepare("SELECT id,stream_id,is_init FROM platform_video_rendition_segments WHERE project_id=? ORDER BY sequence").all(project)
    .map((entry) => [entry.id, entry.stream_id, entry.is_init]),
  [["rendition-segment-0", 0, 1], ["rendition-segment-1", 0, 0]],
);
assert.equal(row("platform_video_captions", project, "caption-a").default_flag, 1);
assert.equal(count("platform_video_caption_segments", project), 2);
assert.equal(row("platform_video_timelines", project, "timeline-a").size, 2048);
assert.deepEqual(
  db.prepare("SELECT kind,last_sequence FROM platform_video_sequences WHERE project_id=? ORDER BY kind").all(project)
    .map((entry) => [entry.kind, entry.last_sequence]),
  [["caption", 51], ["rendition", 31], ["timeline", 71], ["video", 21]],
);
pass("videos, renditions, captions, timelines and sequence watermarks");

// 3. Migration jobs keep status, stage and JSON counters.
assert.equal(count("platform_migrations", project), 1);
assert.equal(count("platform_migrations", other), 1);
const migration = row("platform_migrations", project, "migration-a");
assert.equal(migration.sequence, 81);
assert.equal(migration.status, "completed");
assert.equal(migration.stage, "finished");
const migrationResponse = JSON.parse(migration.response);
assert.equal(migrationResponse.$id, "migration-a");
assert.equal(migrationResponse.$sequence, undefined);
assert.deepEqual(migrationResponse.statusCounters.Database, {
  PENDING: 0, SUCCESS: 1, ERROR: 0, SKIP: 0, PROCESSING: 0, WARNING: 0,
});
assert.deepEqual(migrationResponse.options, { bucketId: "exports", notify: false });
assert.equal(JSON.parse(row("platform_migrations", other, "migration-b").response).errors.length, 1);
pass("migration jobs import and keep counters");

// 4. Reviews keep repository, review, finding, learning, event, usage and report relations.
assert.equal(count("platform_review_installations", project), 2);
assert.equal(count("platform_review_installations", other), 2);
assert.equal(count("platform_review_repositories", project), 1);
assert.equal(count("platform_review_reviews", project), 1);
assert.equal(count("platform_review_findings", project), 2);
assert.equal(count("platform_review_learnings", project), 1);
assert.equal(count("platform_review_events", project), 1);
assert.equal(count("platform_review_usage", project), 1);
assert.equal(count("platform_reports", project), 1);
assert.equal(count("platform_insights", project), 2);
const repository = row("platform_review_repositories", project, "review-repository-a");
assert.equal(repository.sequence, 31);
assert.equal(repository.strength, "expert");
const review = row("platform_review_reviews", project, "review-a");
assert.equal(review.sequence, 41);
assert.equal(review.repository_sequence, 31);
assert.equal(review.status, "completed");
assert.deepEqual(JSON.parse(review.walkthrough), [{
  path: "crates/fullboard/migration/src/services.rs",
  summary: "Adds importers.",
}]);
assert.deepEqual(
  db.prepare("SELECT id,sequence,review_sequence FROM platform_review_findings WHERE project_id=? ORDER BY sequence").all(project)
    .map((entry) => [entry.id, entry.sequence, entry.review_sequence]),
  [["finding-a-1", 51, 41], ["finding-a-2", 52, 41]],
);
assert.equal(row("platform_review_learnings", project, "review-learning-a").repository_sequence, 31);
assert.equal(row("platform_review_events", project, "review-event-a").review_sequence, 41);
assert.equal(row("platform_review_usage", project, "review-usage-a").resource_sequence, 41);
assert.equal(row("platform_review_usage", project, "review-usage-a").input_tokens, 1200);
const report = row("platform_reports", project, "report-a");
assert.equal(report.sequence, 91);
assert.deepEqual(JSON.parse(report.categories), ["security", "performance"]);
assert.deepEqual(
  db.prepare("SELECT id,report_sequence,status FROM platform_insights WHERE project_id=? ORDER BY sequence").all(project)
    .map((entry) => [entry.id, entry.report_sequence, entry.status]),
  [["insight-a-1", 91, "active"], ["insight-a-2", 91, "dismissed"]],
);
// The reference answers an exported CTA through its InsightCTA model
// (label, service, method, params): `url` is not part of it.
assert.deepEqual(JSON.parse(row("platform_insights", project, "insight-a-1").ctas), [
  { label: "Open", service: "", method: "", params: {} },
]);
pass("reviews, reports and insights import with derived relations");

// 5. Notifications keep the console tenant, target project, permissions and read state.
assert.equal(count("platform_notifications"), 2);
const notification = row("platform_notifications", "console", "notification-a");
assert.equal(notification.sequence, 201);
assert.equal(notification.target_project_id, project);
assert.equal(notification.target_project_sequence, "7");
assert.equal(notification.recipient_hash, "recipient-hash-a");
assert.deepEqual(JSON.parse(notification.permissions), ['read("user:console-user")', 'update("user:console-user")']);
assert.equal(notification.created_at, stamp);
assert.equal(notification.first_seen, stamp);
assert.equal(notification.read, 0);
assert.equal(row("platform_notifications", "console", "notification-b").read, 1);
assert.equal(row("platform_notifications", "console", "notification-b").target_project_id, other);
pass("notifications import with tenant and target isolation");

// 6. Usage events and gauges keep values and dimensions.
assert.equal(count("platform_usage_events", project), 1);
assert.equal(count("platform_usage_events", other), 1);
// Users inserts also feed the `users` gauge through the 0110 producer trigger.
assert.equal(
  db.prepare("SELECT count(*) AS total FROM platform_usage_gauges WHERE project_id=? AND metric='storage'").get(project).total,
  1,
);
assert.equal(db.prepare("SELECT value FROM platform_usage_gauges WHERE sequence=?").get(304).value, 3);
const event = db.prepare("SELECT * FROM platform_usage_events WHERE sequence=?").get(302);
assert.equal(event.value, 2.5);
assert.equal(event.time_ms, Date.parse("2026-04-01T01:00:00.000+00:00"));
assert.deepEqual(JSON.parse(event.dimensions), { path: "/v1/storage", method: "POST", status: "201" });
assert.equal(db.prepare("SELECT value FROM platform_usage_gauges WHERE sequence=?").get(303).value, 4096);
pass("usage events and gauges import");

// 7. Monitors and alerts keep rules, counters, acknowledgement and statuses.
assert.equal(count("platform_monitors", project), 1);
assert.equal(count("platform_monitors", other), 1);
assert.equal(count("platform_monitor_alerts", project), 1);
assert.equal(count("platform_monitor_alerts", other), 1);
const monitor = row("platform_monitors", project, "monitor-a");
assert.equal(monitor.sequence, 61);
assert.equal(monitor.status, "firing");
assert.equal(monitor.value, 7_000_000);
assert.deepEqual(JSON.parse(monitor.notify), ["owner"]);
assert.deepEqual(JSON.parse(monitor.rules), [
  '{"method":"greaterThan","attribute":"network.outbound","values":[5000000]}',
]);
const probe = row("platform_monitors", other, "monitor-b");
assert.equal(probe.type, "http");
assert.equal(probe.url, "https://other.example.test/health");
assert.deepEqual(JSON.parse(probe.status_codes), [200, 204]);
assert.deepEqual(JSON.parse(probe.headers), { accept: "application/json" });
assert.equal(probe.enabled, 0);
const alert = row("platform_monitor_alerts", project, "alert-a");
assert.equal(alert.status, "firing");
assert.equal(alert.acknowledged_by, "console-user");
assert.equal(alert.acknowledged_by_name, "Console User");
assert.equal(alert.result, "ok");
assert.deepEqual(JSON.parse(alert.rules), [
  '{"method":"greaterThan","attribute":"network.outbound","values":[5000000]}',
]);
assert.equal(row("platform_monitor_alerts", other, "alert-b").status, "resolved");
assert.deepEqual(
  db.prepare("SELECT kind,high_water FROM platform_monitor_sequences WHERE project_id=? ORDER BY kind").all(project)
    .map((entry) => [entry.kind, entry.high_water]),
  [["alert", 71], ["monitor", 61]],
);
pass("monitors, alerts and sequence watermarks");

// 8. VCS installations keep sealed tokens, repository links and detections.
assert.equal(count("platform_vcs_installations", project), 1);
assert.equal(count("platform_vcs_installations", other), 1);
assert.equal(count("platform_vcs_repositories", project), 1);
assert.equal(count("platform_vcs_detections", project), 1);
const installation = row("platform_vcs_installations", project, "vcs-installation-a");
assert.deepEqual(JSON.parse(installation.access_token), {
  data: "c2VhbGVkLWFjY2Vzcw==",
  nonce: "c2VhbGVkLW5vbmNl",
  version: 1,
});
assert.deepEqual(JSON.parse(installation.refresh_token), {
  data: "c2VhbGVkLXJlZnJlc2g=",
  nonce: "c2VhbGVkLW5vbmNl",
  version: 1,
});
assert.equal(installation.access_token_expiry_ms, 1775005200000);
assert.equal(installation.review_new_repositories, 1);
assert.equal(row("platform_vcs_installations", other, "vcs-installation-b").access_token, "");
const vcsRepository = row("platform_vcs_repositories", project, "vcs-repository-a");
assert.equal(vcsRepository.resource_type, "function");
assert.deepEqual(JSON.parse(vcsRepository.provider_pull_request_ids), ["12", "13"]);
assert.deepEqual(
  JSON.parse(db.prepare("SELECT response FROM platform_vcs_detections WHERE project_id=? AND installation_id=?").get(project, "vcs-installation-a").response),
  { runtime: "node-22", framework: "hono" },
);
assert.equal(count("platform_review_installations", project), 2);
assert.equal(count("platform_review_installations", other), 2);
pass("VCS installations, repositories and detections");

// 9. Schedules keep resource identity, JSON data and activation.
assert.equal(count("platform_schedules"), 2);
const schedule = db.prepare("SELECT * FROM platform_schedules WHERE id=?").get("schedule-a");
assert.equal(schedule.project_id, project);
assert.equal(schedule.project_sequence, "7");
assert.equal(schedule.resource_type, "function");
assert.equal(schedule.resource_id, "function-a");
assert.equal(schedule.resource_sequence, "12");
assert.equal(schedule.interval_minutes, 60);
assert.equal(schedule.active, 1);
assert.equal(schedule.region, "fra");
assert.deepEqual(JSON.parse(schedule.data), { path: "/v1/functions/function-a/executions" });
assert.equal(db.prepare("SELECT data FROM platform_schedules WHERE id=?").get("schedule-b").data, null);
pass("schedules import with JSON data");

// 10. Profile photos import for both owners without the public model fields.
assert.equal(count("platform_user_photos", project), 2);
assert.equal(count("platform_team_photos", project), 1);
const userPhoto = db.prepare("SELECT * FROM platform_user_photos WHERE project_id=? AND user_id=?").get(project, "services-user");
assert.equal(userPhoto.photo_id, "photo-user");
assert.equal(userPhoto.mime_type, "image/png");
assert.equal(userPhoto.size, 2048);
assert.equal(userPhoto.updated_at, stamp);
const teamPhoto = db.prepare("SELECT * FROM platform_team_photos WHERE project_id=? AND team_id=?").get(project, "services-team");
assert.equal(teamPhoto.photo_id, "photo-team");
assert.equal(teamPhoto.mime_type, "image/jpeg");
assert.equal(teamPhoto.size, 4096);
pass("avatars import for users and teams");

const profileUser = row("platform_users", project, "services-user-profile");
assert.deepEqual(JSON.parse(profileUser.alerts_unsubscribed), ["type:usage", "monitor-a"]);
const accountProfile = JSON.parse(profileUser.account_profile);
assert.equal(accountProfile.photoId, "photo-profile");
assert.equal(accountProfile.photoSize, 1024);
pass("users importer keeps alertsUnsubscribed and photo fields");

// 11. Video inserts must not queue historical outbox or webhook deliveries.
assert.equal(count("platform_outbox"), 0);
assert.equal(count("platform_webhook_deliveries"), 0);
pass("video trigger guard suppresses outbox and deliveries");

// 12. The audit command aliases accept the same files.
for (const [mode, file] of [
  ["monitors-sql", "services-alerts.jsonl"],
  ["migration-jobs-sql", "services-migrations.jsonl"],
  ["reports-sql", "services-reviews.jsonl"],
]) {
  db.exec(importFile(mode, file));
}
assert.equal(count("platform_monitors"), 2);
assert.equal(count("platform_monitor_alerts"), 2);
assert.equal(count("platform_migrations"), 2);
assert.equal(count("platform_reports"), 1);
assert.equal(count("platform_insights"), 2);
pass("audit command aliases");

// 13. Re-import is idempotent: row counts, outbox and delivery candidates stay put.
const tables = [
  "platform_users",
  "platform_webhooks",
  "platform_video_profiles",
  "platform_videos",
  "platform_video_renditions",
  "platform_video_rendition_segments",
  "platform_video_captions",
  "platform_video_caption_segments",
  "platform_video_timelines",
  "platform_video_sequences",
  "platform_migrations",
  "platform_review_installations",
  "platform_review_repositories",
  "platform_review_reviews",
  "platform_review_findings",
  "platform_review_learnings",
  "platform_review_events",
  "platform_review_usage",
  "platform_reports",
  "platform_insights",
  "platform_notifications",
  "platform_usage_events",
  "platform_usage_gauges",
  "platform_monitors",
  "platform_monitor_alerts",
  "platform_monitor_sequences",
  "platform_schedules",
  "platform_user_photos",
  "platform_team_photos",
  "platform_vcs_installations",
  "platform_vcs_repositories",
  "platform_vcs_detections",
  "platform_outbox",
  "platform_webhook_deliveries",
];
const snapshot = () => Object.fromEntries(tables.map((table) => [table, count(table)]));
const before = snapshot();
for (const [mode, file] of [
  ["users-sql", "services-users.jsonl"],
  ["webhooks-sql", "services-webhooks.jsonl"],
  ["videos-sql", "services-videos.jsonl"],
  ["migrations-sql", "services-migrations.jsonl"],
  ["reviews-sql", "services-reviews.jsonl"],
  ["notifications-sql", "services-notifications.jsonl"],
  ["usage-sql", "services-usage.jsonl"],
  ["alerts-sql", "services-alerts.jsonl"],
  ["schedules-sql", "services-schedules.jsonl"],
  ["avatars-sql", "services-avatars.jsonl"],
  ["vcs-sql", "services-vcs.jsonl"],
]) {
  db.exec(importFile(mode, file));
}
assert.deepEqual(snapshot(), before);
assert.deepEqual(
  JSON.parse(row("platform_users", project, "services-user-profile").alerts_unsubscribed),
  ["type:usage", "monitor-a"],
);
assert.equal(row("platform_videos", project, "video-a").sequence, 21);
assert.equal(row("platform_notifications", "console", "notification-a").sequence, 201);
pass("re-import is idempotent");

// 10. The database rejects rows for an unknown tenant and unknown parents.
const missingProject = importText("webhooks-sql", JSON.stringify({
  projectId: "missing-project",
  webhook: {
    $id: "webhook-missing",
    $sequence: 1,
    $createdAt: stamp,
    name: "Missing",
    url: "https://missing.example.test/hook",
    events: ["users.*.create"],
    secret: "sealed:unavailable",
  },
}));
assert.throws(() => db.exec(missingProject), /FOREIGN KEY/i);
const missingVideo = importText("videos-sql", JSON.stringify({
  projectId: project,
  renditions: [{
    $id: "rendition-missing",
    $sequence: 99,
    $createdAt: stamp,
    videoId: "missing-video",
    profileId: "profile-360",
    output: "hls",
    status: "pending",
  }],
}));
assert.throws(() => db.exec(missingVideo), /FOREIGN KEY/i);
const missingReport = importText("reviews-sql", JSON.stringify({
  projectId: project,
  insights: [{
    $id: "insight-missing",
    $sequence: 199,
    $createdAt: stamp,
    $updatedAt: stamp,
    reportId: "missing-report",
    reportSequence: 1,
    type: "security.finding",
    severity: "info",
    resourceType: "project",
    resourceId: project,
    title: "Missing report",
  }],
}));
assert.throws(() => db.exec(missingReport), /FOREIGN KEY/i);
pass("foreign keys reject unknown tenants and parents");

// 11. Plaintext secrets are refused before any SQL is emitted.
const plaintext = spawnSync(importer, ["webhooks-sql"], {
  input: JSON.stringify({
    projectId: project,
    webhook: {
      $id: "webhook-plaintext",
      $sequence: 90,
      $createdAt: stamp,
      name: "Plaintext",
      url: "https://plaintext.example.test/hook",
      events: ["users.*.create"],
      secret: "plaintext-webhook-secret",
    },
  }),
});
assert.notEqual(plaintext.status, 0);
assert.match(plaintext.stderr.toString(), /plaintext/);
assert.match(plaintext.stderr.toString(), /sealed:unavailable/);
assert.equal(row("platform_webhooks", project, "webhook-plaintext"), undefined);
pass("plaintext secrets are refused");

// 12. A reference aes-128-gcm envelope is opened and resealed with the current key.
const instanceKey = "synthetic-services-instance-key";
const legacy = (plain) => {
  const key = Buffer.alloc(16);
  Buffer.from(instanceKey).copy(key, 0, 0, 16);
  const iv = Buffer.from("000102030405060708090a0b", "hex");
  const cipher = createCipheriv("aes-128-gcm", key, iv);
  const data = Buffer.concat([cipher.update(plain), cipher.final()]);
  return {
    data: data.toString("base64"),
    method: "aes-128-gcm",
    iv: iv.toString("hex"),
    tag: cipher.getAuthTag().toString("hex"),
    version: "1",
  };
};
const resealed = importText("webhooks-sql", JSON.stringify({
  projectId: project,
  webhook: {
    $id: "webhook-legacy",
    $sequence: 91,
    $createdAt: stamp,
    name: "Legacy",
    url: "https://legacy.example.test/hook",
    events: ["users.*.create"],
    secret: legacy("legacy-webhook-secret"),
  },
}), { _APP_OPENSSL_KEY_V1: instanceKey, _APP_OPENSSL_KEY_CURRENT: "1" });
db.exec(resealed);
const legacyRow = row("platform_webhooks", project, "webhook-legacy");
const legacySecret = JSON.parse(legacyRow.secret);
assert.equal(legacySecret.version, 1);
assert.ok(legacySecret.nonce);
assert.ok(legacySecret.data);
assert.equal(legacyRow.secret.includes("legacy-webhook-secret"), false);
pass("reference envelopes are resealed, never stored as plaintext");

// 13. A webhook without signing material gets a fresh sealed key.
const generated = importText("webhooks-sql", JSON.stringify({
  projectId: project,
  webhook: {
    $id: "webhook-generated",
    $sequence: 92,
    $createdAt: stamp,
    name: "Generated",
    url: "https://generated.example.test/hook",
    events: ["users.*.create"],
  },
}), { _APP_OPENSSL_KEY_V1: instanceKey, _APP_OPENSSL_KEY_CURRENT: "1" });
db.exec(generated);
const generatedSecret = JSON.parse(row("platform_webhooks", project, "webhook-generated").secret);
assert.equal(generatedSecret.version, 1);
assert.ok(generatedSecret.nonce);
assert.ok(generatedSecret.data);
pass("webhooks without a secret get a fresh sealed key");

// 14. Migration jobs refuse credentials outright.
const credentials = spawnSync(importer, ["migration-jobs-sql"], {
  input: JSON.stringify({
    projectId: project,
    migration: {
      $id: "migration-credentials",
      $sequence: 99,
      $createdAt: stamp,
      status: "pending",
      stage: "init",
      source: "Supabase",
      credentials: { token: "do-not-import" },
    },
  }),
});
assert.notEqual(credentials.status, 0);
assert.match(credentials.stderr.toString(), /credentials/);
pass("migration jobs refuse credentials");

console.log(`services-proof: ${passed.length} scenarios passed`);