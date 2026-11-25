// Importers and import-manifest proof.
//
// Usage:
//   node crates/fullboard/migration/fixtures/importers-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory `node:sqlite` database, then runs
// the real JSONL importers for the project/platform, compute (functions and
// sites), messaging, webhook, video, migration, review, report, notification,
// usage, monitor, schedule, avatar and VCS tables. The proof checks:
//
//   * valid imports, foreign keys in apply order, and the columns the public
//     models read back (keys, platforms, deployments, variables, providers,
//     topics, schedules, alerts, usage, photos);
//   * idempotent replay: a second pass over every fixture converges on the same
//     logical rows (volatile rowids, re-sealed nonces and the derived project
//     platforms revision excluded);
//   * foreign-key rejection for a webhook, a deployment, a schedule and an
//     avatar whose parent row is absent;
//   * secret sealing: project keys, compute variables, messaging credentials and
//     webhooks are stored as sealed envelopes bound to their record identity;
//     a reference aes-128-gcm envelope is opened and resealed; plaintext is
//     refused before any SQL is written;
//   * video insertion leaves no `platform_outbox` row behind, so a historical
//     catalogue never fans out `videos.*` events to webhooks or functions;
//   * `import-manifest` and `verify-import` over the completed local D1, using
//     the real commands and a small Wrangler stand-in: a matching manifest
//     passes, a changed row, a changed count, a missing table and a malformed
//     checksum fail, and a project-filtered entry ignores another tenant.
//
// The Wrangler stand-in only implements `d1 execute ... --json --file`: it runs
// the query against the same SQLite file with `node:sqlite` and prints
// `[{"results":[...],"success":true}]`. No Cloudflare account and no network
// access are used.

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createCipheriv, createDecipheriv, createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: importers-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const wranglerConfig = resolve(here, "../../worker/wrangler.toml");
const instanceKey = "synthetic-importers-proof-key";
const env = { ...process.env, _APP_OPENSSL_KEY_V1: instanceKey, _APP_OPENSSL_KEY_CURRENT: "1" };
const stamp = "2026-04-01T00:00:00.000+00:00";

const workspace = mkdtempSync(join(tmpdir(), "fullboard-importers-"));
const databaseFile = join(workspace, "importers.sqlite");
const db = new DatabaseSync(databaseFile);
db.exec("PRAGMA foreign_keys=ON;");

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

/* ------------------------------------------------------------------ */
/* Wrangler stand-in                                                   */
/* ------------------------------------------------------------------ */

const fakeWrangler = join(workspace, "wrangler.mjs");
writeFileSync(
  fakeWrangler,
  `import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
const args = process.argv.slice(2);
const file = args[args.indexOf("--file") + 1];
const state = args[args.indexOf("--persist-to") + 1];
const db = new DatabaseSync(state + "/importers.sqlite");
const sql = readFileSync(file, "utf8").trim().replace(/;+$/, "");
const rows = db.prepare(sql).all().map((row) => ({ ...row }));
console.log(JSON.stringify([{ results: rows, success: true }]));
`,
);
const wrangler = join(workspace, "wrangler");
writeFileSync(wrangler, `#!/bin/sh\nexec node '${fakeWrangler.replaceAll("'", "'\\''")}' "$@"\n`);
execFileSync("chmod", ["755", wrangler]);

/* ------------------------------------------------------------------ */
/* Import helpers                                                      */
/* ------------------------------------------------------------------ */

const fixture = (name) => readFileSync(resolve(here, name));
const importText = (mode, text, extraEnv = {}) =>
  execFileSync(importer, [mode], { input: text, env: { ...env, ...extraEnv } }).toString();
const importFile = (mode, name) => importText(mode, fixture(name));
const apply = (mode, name) => db.exec(importFile(mode, name));
const refuse = (mode, text) => spawnSync(importer, [mode], { input: text, env });

const count = (table, project) =>
  project === undefined
    ? db.prepare(`SELECT count(*) AS total FROM "${table}"`).get().total
    : db.prepare(`SELECT count(*) AS total FROM "${table}" WHERE project_id=?`).get(project).total;
const one = (sql, ...args) => db.prepare(sql).get(...args);

const deriveKey = (secret) =>
  createHash("sha256").update("appwrite cloudflare auth storage v1\0").update(secret).digest();
const openSealed = (value, context) => {
  const sealed = typeof value === "string" ? JSON.parse(value) : value;
  assert.equal(sealed.version, 1);
  const decipher = createDecipheriv(
    "aes-256-gcm",
    deriveKey(instanceKey),
    Buffer.from(sealed.nonce, "base64"),
  );
  decipher.setAAD(Buffer.from(JSON.stringify(context)));
  const data = Buffer.from(sealed.data, "base64");
  decipher.setAuthTag(data.subarray(data.length - 16));
  return Buffer.concat([decipher.update(data.subarray(0, data.length - 16)), decipher.final()]).toString();
};
const legacy = (value) => {
  const key = Buffer.alloc(16);
  Buffer.from(instanceKey).copy(key, 0, 0, 16);
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-128-gcm", key, nonce);
  const data = Buffer.concat([cipher.update(value), cipher.final()]);
  return {
    data: data.toString("base64"),
    method: "aes-128-gcm",
    iv: nonce.toString("hex"),
    tag: cipher.getAuthTag().toString("hex"),
    version: "1",
  };
};

/* ------------------------------------------------------------------ */
/* Schema and base rows                                                */
/* ------------------------------------------------------------------ */

const migrationFiles = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
for (const file of migrationFiles) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}
assert.ok(
  one("SELECT 1 AS present FROM sqlite_master WHERE type='table' AND name='platform_webhooks'").present,
);
pass(`migrations apply (${migrationFiles.length} files)`);

for (const project of [
  "parity-services",
  "parity-services-other",
  "parity-providers-a",
  "parity-providers-b",
  "parity-messaging-a",
  "parity-messaging-b",
]) {
  db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
}
for (const user of ["services-user", "services-user-2", "messaging-owner"]) {
  db.prepare(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES(?,?,1,0,1,'{}')",
  ).run(user === "messaging-owner" ? "parity-messaging-a" : "parity-services", user);
}
db.prepare(
  "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,'Services team',?,?)",
).run("parity-services", "services-team", stamp, stamp);

/* ------------------------------------------------------------------ */
/* 1. Projects: metadata, keys and client platforms                    */
/* ------------------------------------------------------------------ */

const projectSql = [
  ["avatars-projects.jsonl"],
  ["compute-catalog-projects.jsonl"],
  ["compute-variable-projects.jsonl"],
];
for (const [name] of projectSql) {
  apply("projects-sql", name);
}
const inlineProject = {
  $id: "importers-keys",
  $sequence: "9901",
  $createdAt: stamp,
  $updatedAt: stamp,
  name: "Importers keys",
  teamId: "services-team",
  teamInternalId: "31",
  region: "fra",
  apis: { rest: true, graphql: false },
  services: { account: true, users: true, storage: true },
  auths: { duration: 7200, limit: 60 },
  platforms: [
    { $id: "platform-web", $createdAt: stamp, $updatedAt: stamp, type: "web", hostname: "app.example.test" },
    { $id: "platform-android", $createdAt: stamp, $updatedAt: stamp, type: "android", key: "AA:BB:CC" },
  ],
  keys: [
    {
      $id: "key-a",
      $createdAt: stamp,
      $updatedAt: stamp,
      secret: "standard_importers_proof_key",
      scopes: ["users.read", "storage.read"],
      expire: null,
    },
  ],
};
const inlineSql = importText("projects-sql", JSON.stringify(inlineProject));
db.exec(inlineSql);
assert.ok(count("platform_projects") >= 14);
const inline = one("SELECT * FROM platform_projects WHERE id='importers-keys'");
assert.equal(inline.rest_enabled, 1);
assert.equal(inline.graphql_enabled, 0);
assert.equal(inline.sessions_invalidated_at_ms, null);
assert.equal(JSON.parse(inline.project_metadata).teamId, "services-team");
assert.equal(JSON.parse(inline.project_metadata).sourceSequence, "9901");
assert.equal(JSON.parse(inline.project_metadata).region, "fra");
assert.equal(JSON.parse(inline.auth_policy).duration, 7200);
assert.equal(one("SELECT count(*) AS total FROM platform_client_registrations WHERE project_id='importers-keys'").total, 2);
const registration = one(
  "SELECT document FROM platform_client_registrations WHERE project_id='importers-keys' AND id='platform-web'",
);
assert.equal(JSON.parse(registration.document).hostname, "app.example.test");
const key = one("SELECT * FROM platform_project_keys WHERE project_id='importers-keys' AND id='key-a'");
assert.equal(key.secret_digest, createHash("sha256").update("standard_importers_proof_key").digest("hex"));
assert.equal(key.sealed_secret.includes("standard_importers_proof_key"), false);
assert.equal(
  openSealed(key.sealed_secret, ["importers-keys", "", "project-api-key", "key-a"]),
  "standard_importers_proof_key",
);
pass("project metadata, client platforms and sealed project keys");

/* ------------------------------------------------------------------ */
/* 2. Compute: functions, sites, deployments and variables             */
/* ------------------------------------------------------------------ */

apply("compute-sql", "compute-catalog.jsonl");
apply("compute-sql", "compute-variable-resources.jsonl");
const kinds = Object.fromEntries(
  db.prepare("SELECT kind,count(*) AS total FROM platform_compute_resources GROUP BY kind").all().map((row) => [row.kind, row.total]),
);
assert.deepEqual(kinds, { function: 6, site: 3 });
assert.equal(
  one("SELECT count(*) AS total FROM platform_compute_deployments WHERE resource_kind='function'").total,
  9,
);
assert.equal(one("SELECT count(*) AS total FROM platform_compute_deployments WHERE resource_kind='site'").total, 3);
const deployment = one(
  "SELECT * FROM platform_compute_deployments WHERE project_id='parity-compute-a' AND id='shared-build'",
);
assert.equal(deployment.resource_id, "shared-job");
assert.equal(deployment.status, "ready");
assert.equal(deployment.resource_sequence, "1811");
const secretVariable = one(
  "SELECT * FROM platform_compute_variables WHERE project_id='parity-proxy-a' AND id='env-secret'",
);
assert.equal(secretVariable.secret, 1);
assert.equal(secretVariable.value, null);
assert.equal(secretVariable.sealed.includes("synthetic-private-a"), false);
assert.equal(
  openSealed(secretVariable.sealed, ["parity-proxy-a", "function/worker-function/1011", "compute-variable", "env-secret"]),
  "synthetic-private-a",
);
assert.equal(
  one("SELECT value FROM platform_compute_variables WHERE project_id='parity-proxy-a' AND id='env-marker'").value,
  "synthetic-schedule-a",
);
pass("compute resources, deployments and sealed environment variables");

/* ------------------------------------------------------------------ */
/* 3. Messaging: providers, topics and subscribers                     */
/* ------------------------------------------------------------------ */

apply("messaging-sql", "messaging-provider-documents.jsonl");
apply("messaging-sql", "messaging-documents.jsonl");
assert.equal(count("platform_messaging_provider_catalog"), 2);
const provider = one(
  "SELECT * FROM platform_messaging_provider_catalog WHERE project_id='parity-providers-a' AND id='legacy'",
);
assert.equal(provider.provider, "apns");
assert.equal(provider.channel, "push");
assert.equal(provider.apns_bundle, "com.example.primary");
assert.equal(provider.sealed_credentials.includes("synthetic-imported-auth-key"), false);
assert.deepEqual(
  JSON.parse(openSealed(provider.sealed_credentials, ["parity-providers-a", "", "messaging-provider", "legacy"])),
  {
    authKey: "synthetic-imported-auth-key",
    authKeyId: "KEY01",
    teamId: "TEAM01",
    bundleId: "com.example.old",
    bundle: "com.example.primary",
  },
);
assert.equal(count("platform_messaging_topics"), 3);
assert.equal(one("SELECT count(*) AS total FROM platform_messaging_topics WHERE project_id='parity-messaging-a'").total, 2);
assert.equal(one("SELECT count(*) AS total FROM platform_messaging_subscribers WHERE project_id='parity-messaging-a'").total, 1);
assert.equal(
  one("SELECT topic_id FROM platform_messaging_subscribers WHERE project_id='parity-messaging-a'").topic_id,
  "seed",
);
pass("messaging providers, topics and subscribers with sealed credentials");

/* ------------------------------------------------------------------ */
/* 4. Services: webhooks, videos, jobs, reviews, usage, alerts, ...    */
/* ------------------------------------------------------------------ */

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
  apply(mode, file);
}
assert.equal(count("platform_webhooks"), 2);
const webhook = one("SELECT * FROM platform_webhooks WHERE project_id='parity-services' AND id='webhook-a'");
assert.equal(webhook.sequence, 11);
assert.deepEqual(JSON.parse(webhook.events), ["users.*.create", "databases.*.documents.*.create"]);
assert.deepEqual(JSON.parse(webhook.secret), {
  data: "c2VhbGVkLXNlY3JldA==",
  nonce: "c2VhbGVkLW5vbmNl",
  version: 1,
});
assert.equal(one("SELECT enabled FROM platform_webhooks WHERE project_id='parity-services-other'").enabled, 0);

assert.equal(count("platform_videos"), 2);
assert.equal(count("platform_video_renditions"), 1);
assert.equal(count("platform_video_rendition_segments"), 2);
assert.equal(count("platform_video_captions"), 1);
assert.equal(count("platform_video_caption_segments"), 2);
assert.equal(count("platform_video_timelines"), 1);
assert.equal(one("SELECT count(*) AS total FROM platform_outbox").total, 0);

assert.equal(count("platform_migrations"), 2);
assert.equal(one("SELECT status FROM platform_migrations WHERE project_id='parity-services'").status, "completed");
assert.equal(count("platform_review_installations"), 4);
assert.equal(count("platform_review_repositories"), 1);
assert.equal(count("platform_review_reviews"), 1);
assert.equal(count("platform_review_findings"), 2);
assert.equal(count("platform_review_learnings"), 1);
assert.equal(count("platform_review_events"), 1);
assert.equal(count("platform_review_usage"), 1);
assert.equal(count("platform_reports"), 1);
assert.equal(count("platform_insights"), 2);
assert.equal(count("platform_notifications"), 2);
assert.equal(one("SELECT count(*) AS total FROM platform_usage_events WHERE project_id='parity-services'").total, 1);
assert.equal(count("platform_monitors"), 2);
assert.equal(count("platform_monitor_alerts"), 2);
assert.equal(one("SELECT severity FROM platform_monitors WHERE project_id='parity-services' ORDER BY sequence").severity, "warning");
assert.equal(count("platform_schedules"), 2);
assert.equal(one("SELECT resource_type FROM platform_schedules WHERE id='schedule-a'").resource_type, "function");
assert.equal(count("platform_user_photos"), 2);
assert.equal(count("platform_team_photos"), 1);
assert.equal(one("SELECT photo_id FROM platform_user_photos WHERE project_id='parity-services' AND user_id='services-user'").photo_id, "photo-user");
assert.equal(count("platform_vcs_installations"), 2);
assert.equal(count("platform_vcs_repositories"), 1);
assert.equal(count("platform_vcs_detections"), 1);
pass("webhooks, videos, jobs, reviews, reports, notifications, usage, alerts, schedules, avatars and VCS");

/* ------------------------------------------------------------------ */
/* 5. Secret sealing and plaintext refusal                             */
/* ------------------------------------------------------------------ */

const generated = {
  version: 1,
  nonce: randomBytes(12).toString("base64"),
  data: "",
};
const generatedPlain = "generated-webhook-secret";
{
  const keyBytes = deriveKey(instanceKey);
  const cipher = createCipheriv("aes-256-gcm", keyBytes, Buffer.from(generated.nonce, "base64"));
  cipher.setAAD(Buffer.from(JSON.stringify(["importers-keys", "", "webhook-signature", "generated-hook"])));
  const body = Buffer.concat([cipher.update(generatedPlain), cipher.final()]);
  generated.data = Buffer.concat([body, cipher.getAuthTag()]).toString("base64");
}
const generatedSql = importText(
  "webhooks-sql",
  JSON.stringify({
    projectId: "importers-keys",
    webhook: {
      $id: "generated-hook",
      $sequence: 3,
      $createdAt: stamp,
      name: "Generated",
      url: "https://generated.example.test/hook",
      events: ["users.*.create"],
      secret: generated,
    },
  }),
);
db.exec(generatedSql);
assert.equal(
  openSealed(
    one("SELECT secret FROM platform_webhooks WHERE project_id='importers-keys' AND id='generated-hook'").secret,
    ["importers-keys", "", "webhook-signature", "generated-hook"],
  ),
  generatedPlain,
);
const resealedSql = importText(
  "webhooks-sql",
  JSON.stringify({
    projectId: "importers-keys",
    webhook: {
      $id: "legacy-hook",
      $sequence: 4,
      $createdAt: stamp,
      name: "Legacy",
      url: "https://legacy.example.test/hook",
      events: ["users.*.create"],
      secret: legacy("legacy-webhook-secret"),
    },
  }),
);
db.exec(resealedSql);
const resealed = one("SELECT secret FROM platform_webhooks WHERE project_id='importers-keys' AND id='legacy-hook'");
assert.equal(resealed.secret.includes("legacy-webhook-secret"), false);
assert.equal(
  openSealed(resealed.secret, ["importers-keys", "", "webhook-signature", "legacy-hook"]),
  "legacy-webhook-secret",
);
const plaintext = refuse(
  "webhooks-sql",
  JSON.stringify({
    projectId: "importers-keys",
    webhook: {
      $id: "plaintext-hook",
      $sequence: 5,
      $createdAt: stamp,
      name: "Plaintext",
      url: "https://plaintext.example.test/hook",
      events: ["users.*.create"],
      secret: "do-not-store-me",
    },
  }),
);
assert.notEqual(plaintext.status, 0);
assert.equal(plaintext.stdout.toString(), "");
assert.match(plaintext.stderr.toString(), /plaintext and was refused/);
assert.equal(one("SELECT count(*) AS total FROM platform_webhooks WHERE id='plaintext-hook'").total, 0);
pass("sealed webhook envelopes, legacy resealing and plaintext refusal");

/* ------------------------------------------------------------------ */
/* 6. Idempotent replay                                               */
/* ------------------------------------------------------------------ */

const schemaTables = db
  .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'platform_%' ORDER BY name")
  .all()
  .map((row) => row.name)
  .filter((table) => !/(_data|_idx|_content|_docsize|_config)$/.test(table));
const volatile = new Set(["sequence", "revision", "mutation_token", "sealed", "sealed_credentials", "sealed_secret"]);
const snapshot = () =>
  Object.fromEntries(
    schemaTables.map((table) => {
      const rows = db.prepare(`SELECT * FROM "${table}"`).all();
      const normalized = rows
        .map((row) => {
          for (const field of volatile) delete row[field];
          if (table === "platform_projects") delete row.project_metadata;
          return JSON.stringify(Object.fromEntries(Object.entries(row).sort()));
        })
        .sort();
      return [table, normalized];
    }),
  );
const before = snapshot();
for (const [mode, file] of [
  ["projects-sql", "avatars-projects.jsonl"],
  ["projects-sql", "compute-catalog-projects.jsonl"],
  ["projects-sql", "compute-variable-projects.jsonl"],
  ["compute-sql", "compute-catalog.jsonl"],
  ["compute-sql", "compute-variable-resources.jsonl"],
  ["messaging-sql", "messaging-provider-documents.jsonl"],
  ["messaging-sql", "messaging-documents.jsonl"],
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
  apply(mode, file);
}
const after = snapshot();
for (const table of schemaTables) {
  assert.deepEqual(after[table], before[table], `${table} did not converge on replay`);
}
assert.equal(one("SELECT count(*) AS total FROM platform_outbox").total, 0);
pass(`idempotent replay converges across ${schemaTables.length} tables`);

/* ------------------------------------------------------------------ */
/* 7. Foreign-key rejection                                           */
/* ------------------------------------------------------------------ */

const absentHook = importFile("webhooks-sql", "services-webhooks.jsonl");
const absentHookSql = absentHook.split("\n").map((line) => line.replace(/parity-services-other/g, "absent-project")).join("\n");
assert.throws(() => db.exec(absentHookSql), /FOREIGN KEY constraint failed/);

const compute = importFile("compute-sql", "compute-catalog.jsonl")
  .replaceAll("'parity-compute-a'", "'absent-compute-a'")
  .replaceAll("'parity-compute-b'", "'absent-compute-b'");
const deploymentOnly = compute.slice(compute.indexOf("INSERT INTO platform_compute_deployments"));
assert.ok(deploymentOnly.startsWith("INSERT INTO platform_compute_deployments"));
assert.throws(() => db.exec(deploymentOnly), /FOREIGN KEY constraint failed/);

const scheduleSql = importText(
  "schedules-sql",
  JSON.stringify({
    projectId: "absent-project",
    schedule: {
      $id: "schedule-absent",
      $createdAt: stamp,
      resourceType: "function",
      resourceId: "absent-function",
      resourceUpdatedAt: stamp,
      schedule: "0 * * * *",
      interval: 60,
      active: true,
    },
  }),
);
assert.throws(() => db.exec(scheduleSql), /FOREIGN KEY constraint failed/);

const avatarSql = importText(
  "avatars-sql",
  JSON.stringify({
    kind: "user",
    projectId: "parity-services",
    photo: {
      ownerId: "absent-user",
      photoId: "photo-absent",
      mimeType: "image/png",
      size: 10,
      updatedAt: stamp,
    },
  }),
);
assert.throws(() => db.exec(avatarSql), /FOREIGN KEY constraint failed/);
pass("foreign keys reject a webhook, deployment, schedule and avatar with an absent parent");

/* ------------------------------------------------------------------ */
/* 8. Manifest freeze and verification                                */
/* ------------------------------------------------------------------ */

const manifestTables = [
  "platform_projects",
  "platform_project_keys",
  "platform_client_registrations",
  "platform_project_oauth2",
  "platform_compute_resources",
  "platform_compute_deployments",
  "platform_compute_variables",
  "platform_messaging_provider_catalog",
  "platform_messaging_topics",
  "platform_messaging_subscribers",
  "platform_messaging_messages",
  "platform_messaging_push_ledger",
  "platform_webhooks",
  "platform_videos",
  "platform_video_profiles",
  "platform_video_renditions",
  "platform_video_rendition_segments",
  "platform_video_captions",
  "platform_video_caption_segments",
  "platform_video_timelines",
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
  "platform_schedules",
  "platform_user_photos",
  "platform_team_photos",
  "platform_vcs_installations",
  "platform_vcs_repositories",
  "platform_vcs_detections",
  "platform_outbox",
];
const skeleton = manifestTables.map((table) => ({ table }));
skeleton.push({ table: "platform_webhooks", projectId: "parity-services" });
const freeze = (entries) =>
  execFileSync(importer, ["import-manifest", wrangler, wranglerConfig, workspace], {
    input: entries.map((entry) => JSON.stringify(entry)).join("\n"),
    env,
  })
    .toString()
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
const manifest = freeze(skeleton);
assert.equal(manifest.length, skeleton.length);
for (const entry of manifest) {
  assert.equal(typeof entry.checksum, "string");
  assert.equal(entry.checksum.length, 64);
  assert.equal(entry.count, count(entry.table, entry.projectId));
}
const manifestFile = join(workspace, "manifest.jsonl");
writeFileSync(manifestFile, `${manifest.map((entry) => JSON.stringify(entry)).join("\n")}\n`);
const verify = (file) =>
  spawnSync(importer, ["verify-import", wrangler, wranglerConfig, workspace, file], { env });
const report = (result) =>
  result.stdout
    .toString()
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));

let verification = verify(manifestFile);
assert.equal(verification.status, 0, verification.stderr.toString());
let lines = report(verification);
assert.equal(lines.length, manifest.length + 1);
assert.equal(lines.at(-1).status, "ok");
assert.equal(lines.at(-1).mismatches, 0);

// A changed row in the scoped project fails the checksum.
db.prepare("UPDATE platform_webhooks SET name='tampered' WHERE project_id='parity-services' AND id='webhook-a'").run();
verification = verify(manifestFile);
assert.notEqual(verification.status, 0);
lines = report(verification);
const changed = lines.find((line) => line.table === "platform_webhooks" && line.projectId === "parity-services");
assert.equal(changed.status, "checksum_mismatch");
assert.notEqual(changed.expected_checksum, changed.observed_checksum);
assert.equal(lines.at(-1).status, "mismatch");
apply("webhooks-sql", "services-webhooks.jsonl");

// A changed row in another tenant is outside a project-filtered entry.
const scopedFile = join(workspace, "scoped.jsonl");
writeFileSync(
  scopedFile,
  `${JSON.stringify(manifest.find((entry) => entry.table === "platform_webhooks" && entry.projectId === "parity-services"))}\n`,
);
db.prepare("UPDATE platform_webhooks SET name='other-tampered' WHERE project_id='parity-services-other'").run();
verification = verify(scopedFile);
assert.equal(verification.status, 0, "a project-filtered entry ignores another tenant");
apply("webhooks-sql", "services-webhooks.jsonl");

// A count mismatch is reported without reading the rows as a match.
const countFile = join(workspace, "count.jsonl");
writeFileSync(
  countFile,
  `${JSON.stringify({
    table: "platform_schedules",
    count: count("platform_schedules") + 1,
    checksum: manifest.find((entry) => entry.table === "platform_schedules").checksum,
  })}\n`,
);
verification = verify(countFile);
assert.notEqual(verification.status, 0);
assert.equal(report(verification).at(-2).status, "count_mismatch");

// A table absent from D1 and a malformed checksum both fail.
const absentFile = join(workspace, "absent.jsonl");
writeFileSync(
  absentFile,
  `${JSON.stringify({ table: "platform_absent", count: 0, checksum: "0".repeat(64) })}\n`,
);
verification = verify(absentFile);
assert.notEqual(verification.status, 0);
assert.equal(report(verification)[0].status, "error");
assert.match(report(verification)[0].detail, /table is absent from D1/);

const malformedFile = join(workspace, "malformed.jsonl");
writeFileSync(malformedFile, `${JSON.stringify({ table: "platform_webhooks", count: 1, checksum: "abc" })}\n`);
verification = verify(malformedFile);
assert.notEqual(verification.status, 0);
assert.match(verification.stderr.toString(), /checksum must be 64 hexadecimal characters/);

const duplicate = spawnSync(importer, ["import-manifest", wrangler, wranglerConfig, workspace], {
  input: '{"table":"platform_webhooks"}\n{"table":"platform_webhooks"}\n',
  env,
});
assert.notEqual(duplicate.status, 0);
assert.match(duplicate.stderr.toString(), /duplicate table\/project entry/);

verification = verify(manifestFile);
assert.equal(verification.status, 0, verification.stderr.toString());
pass(`import-manifest freezes ${manifest.length} entries and verify-import rejects drift`);

console.log(`importers-proof: ${passed.length} scenarios passed across ${migrationFiles.length} migrations`);

db.close();
rmSync(workspace, { recursive: true, force: true });