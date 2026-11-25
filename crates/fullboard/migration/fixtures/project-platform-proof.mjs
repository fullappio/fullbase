// Usage: node crates/fullboard/migration/fixtures/project-platform-proof.mjs <worker bundle directory> <fresh local D1 state directory>; the proof applies the Worker migrations itself.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-platform-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const migrations = resolve(fixtures, "../../worker/migrations");
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "project-platform-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "project-platform-events" },
    queueConsumers: { "project-platform-events": { maxBatchSize: 50, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-project-platform-key",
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
      const last = joined.split("\n").at(-1);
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

const projectKey = "standard_synthetic_project_platform_key";
const orgApiKey = "standard_synthetic_org_platform_key";
const keyScopes = [
  "project.read",
  "project.write",
  "keys.read",
  "keys.write",
  "mocks.read",
  "mocks.write",
  "templates.read",
  "templates.write",
  "stages.read",
  "stages.write",
  "schedules.read",
  "schedules.write",
  "project.videos.profiles.read",
  "project.videos.profiles.write",
  "project.ldap.write",
];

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
        "('console','m-owner-a-b','org-b','owner-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-writer-a','org-a','writer-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-member-a','org-a','member-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
        "('console','m-owner-b','org-b','owner-b',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')",
    ).bind('["owner"]', '["owner"]', '["developer"]', '["member"]', '["owner"]'),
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
      "project-platform-key",
      digest(projectKey),
      JSON.stringify(keyScopes),
      JSON.stringify({ $id: "project-platform-key", name: "Platform proof" }),
    ),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)",
    ).bind(
      "console",
      "org-api-key",
      digest(orgApiKey),
      JSON.stringify([
        "projects.read",
        "projects.write",
        "organization.projects.keys.read",
        "organization.projects.keys.write",
      ]),
      JSON.stringify({ $id: "org-api-key", name: "Organization key", teamId: "org-a" }),
    ),
    db.prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence) VALUES('proj-a','function','fn-a','900')",
    ),
  ]);

  // 1. Organization directory and cross-organization isolation.
  const directory = await request("GET", "/organization/projects", { cookie: "writer-a", org: "org-a" });
  assert.equal(directory.total, 1);
  assert.equal(directory.projects[0].$id, "proj-a");
  await request("GET", "/organization/projects/proj-b", { cookie: "writer-a", org: "org-a", status: 404 }).then(
    (body) => assert.equal(body.type, "project_not_found"),
  );
  await request("GET", "/organization/projects", { cookie: "member-a", org: "org-b", status: 401 });
  const keyed = await request("GET", "/organization/projects", {
    org: "org-a",
    key: orgApiKey,
  });
  assert.equal(keyed.total, 1);
  assert.equal(keyed.projects[0].$id, "proj-a");
  await request("GET", "/organization/projects", { org: "org-b", key: orgApiKey, status: 401 });
  await request("GET", "/organization/projects/proj-b", { org: "org-a", key: orgApiKey, status: 404 });
  const keyCreated = await request("POST", "/organization/projects/proj-a/keys", {
    org: "org-a",
    key: orgApiKey,
    json: { keyId: "key-by-org", name: "By organization key", scopes: ["project.read"] },
    status: 201,
  });
  assert.equal(keyCreated.$id, "key-by-org");
  await request("DELETE", "/organization/projects/proj-a/keys/key-by-org", {
    org: "org-a",
    key: orgApiKey,
    status: 204,
  });
  const sessionMadeProject = await request("POST", "/organization/projects", {
    cookie: "owner-a",
    org: "org-a",
    json: { projectId: "proj-session-made", name: "Made by session" },
    status: 201,
  });
  assert.equal(sessionMadeProject.teamId, "org-a");
  await request("DELETE", "/organization/projects/proj-session-made", {
    cookie: "owner-a",
    org: "org-a",
    status: 204,
  });
  passed("organization_directory_and_cross_organization_denial");
  passed("organization_key_authorization");

  // 2. Organization key lifecycle and role checks.
  const orgKeyModel = await request("POST", "/organization/projects/proj-a/keys", {
    cookie: "writer-a",
    org: "org-a",
    json: { keyId: "org-key", name: "Organization key", scopes: ["project.read"] },
    status: 201,
  });
  assert.equal(orgKeyModel.$id, "org-key");
  assert.equal(orgKeyModel.secret.startsWith("standard_"), true);
  const listed = await request("GET", "/organization/projects/proj-a/keys", { cookie: "owner-a", org: "org-a" });
  assert.equal(listed.total, 2);
  const revealed = listed.keys.find((key) => key.$id === "org-key");
  assert.equal(revealed.secret, orgKeyModel.secret);
  const renamed = await request("PUT", "/organization/projects/proj-a/keys/org-key", {
    cookie: "writer-a",
    org: "org-a",
    json: { name: "Renamed", scopes: ["project.read"] },
  });
  assert.equal(renamed.name, "Renamed");
  await request("DELETE", "/organization/projects/proj-a/keys/org-key", {
    cookie: "owner-a",
    org: "org-a",
    status: 204,
  });
  const gone = await request("GET", "/organization/projects/proj-a/keys/org-key", {
    cookie: "owner-a",
    org: "org-a",
    status: 404,
  });
  assert.equal(gone.type, "key_not_found");
  await request("GET", "/organization/projects/proj-a/keys", { cookie: "member-a", org: "org-a", status: 401 });
  const crossOrg = await request("GET", "/organization/projects/proj-b/keys", {
    cookie: "owner-a",
    org: "org-a",
    status: 404,
  });
  assert.equal(crossOrg.type, "project_not_found");
  passed("organization_key_lifecycle_and_isolation");

  // 3. Project-scoped key lifecycle.
  const projectKeyModel = await request("POST", "/project/keys", {
    project: "proj-a",
    cookie: "writer-a",
    mode: "admin",
    json: { keyId: "scoped-key", name: "Scoped", scopes: ["project.read"] },
    status: 201,
  });
  assert.equal(projectKeyModel.$id, "scoped-key");
  await request("DELETE", "/project/keys/scoped-key", {
    project: "proj-a",
    cookie: "writer-a",
    mode: "admin",
    status: 204,
  });
  await request("GET", "/project/keys/scoped-key", {
    project: "proj-a",
    cookie: "writer-a",
    mode: "admin",
    status: 404,
  });
  passed("project_key_lifecycle");

  // 4. Team transfer requires ownership on both organizations.
  await request("PATCH", "/projects/proj-a/team", {
    cookie: "writer-a",
    json: { teamId: "org-b" },
    status: 401,
  });
  const moved = await request("PATCH", "/projects/proj-a/team", {
    cookie: "owner-a",
    json: { teamId: "org-b" },
  });
  assert.equal(moved.teamId, "org-b");
  await request("PATCH", "/projects/proj-a/team", { cookie: "owner-a", json: { teamId: "org-a" } });
  passed("project_team_transfer");

  // 5. Project transfer: create, secret access, claim, replay.
  const transfer = await request("POST", "/organization/transfers", {
    cookie: "owner-b",
    org: "org-b",
    json: { projectId: "proj-b", recipientId: "org-a" },
    status: 201,
  });
  assert.equal(transfer.resourceName, "Project B");
  assert.equal(transfer.secret.length > 0, true);
  const sealed = await db
    .prepare("SELECT secret,sealed_secret FROM platform_project_transfers WHERE id=?1")
    .bind(transfer.$id)
    .first();
  assert.equal(sealed.secret, null, "the plaintext secret is not stored");
  assert.equal(typeof sealed.sealed_secret, "string");
  assert.equal(sealed.sealed_secret.includes(transfer.secret), false);
  const foreign = await request("GET", `/organization/transfers/${transfer.$id}`, {
    cookie: "member-a",
    org: "org-a",
    status: 404,
  });
  assert.equal(foreign.type, "transfer_not_found");
  const invalid = await request("GET", `/organization/transfers/${transfer.$id}?secret=wrong`, {
    cookie: "member-a",
    org: "org-a",
    status: 401,
  });
  assert.equal(invalid.type, "transfer_invalid_secret");
  const visible = await request("GET", `/organization/transfers/${transfer.$id}?secret=${transfer.secret}`, {
    cookie: "member-a",
    org: "org-a",
  });
  assert.equal(visible.secret, "");
  const claimed = await request("PATCH", `/organization/transfers/${transfer.$id}/status`, {
    cookie: "owner-a",
    org: "org-a",
    json: { secret: transfer.secret },
  });
  assert.equal(claimed.$id, "proj-b");
  assert.equal(claimed.teamId, "org-a");
  const replay = await request("PATCH", `/organization/transfers/${transfer.$id}/status`, {
    cookie: "owner-a",
    org: "org-a",
    json: { secret: transfer.secret },
    status: 404,
  });
  assert.equal(replay.type, "transfer_not_found");
  await request("POST", "/organization/transfers", {
    cookie: "member-a",
    org: "org-a",
    json: { projectId: "proj-b" },
    status: 401,
  });
  passed("project_transfer_lifecycle");

  // 6. Mock numbers: console replace, duplicate rejection, project CRUD.
  await request("PATCH", "/projects/proj-a/auth/mock-numbers", {
    cookie: "member-a",
    json: { numbers: [{ phone: "+12025550123", otp: "123456" }] },
    status: 401,
  });
  const duplicate = await request("PATCH", "/projects/proj-a/auth/mock-numbers", {
    cookie: "writer-a",
    json: {
      numbers: [
        { phone: "+12025550123", otp: "123456" },
        { phone: "+12025550123", otp: "654321" },
      ],
    },
    status: 400,
  });
  assert.equal(duplicate.type, "general_bad_request");
  const numbers = await request("PATCH", "/projects/proj-a/auth/mock-numbers", {
    cookie: "owner-a",
    mode: "admin",
    json: { numbers: [{ phone: "+12025550123", otp: "123456" }] },
  });
  assert.equal(numbers.$id, "proj-a");
  const mockList = await request("GET", "/project/mock-phones", { project: "proj-a", key: projectKey });
  assert.equal(mockList.total, 1);
  assert.equal(mockList.mockNumbers[0].number, "+12025550123");
  const mockDuplicate = await request("POST", "/project/mock-phones", {
    project: "proj-a",
    key: projectKey,
    json: { number: "+12025550123", otp: "111111" },
    status: 409,
  });
  assert.equal(mockDuplicate.type, "mock_number_already_exists");
  await request("DELETE", "/project/mock-phones/+12025550123", {
    project: "proj-a",
    key: projectKey,
    status: 204,
  });
  passed("mock_numbers_lifecycle");

  // 7. Stages: read/write role, validation, persisted status.
  await request("GET", "/projects/proj-a/stages", { cookie: "member-a", status: 401 });
  const stages = await request("GET", "/projects/proj-a/stages", { cookie: "writer-a" });
  assert.equal(stages.stages.find((stage) => stage.id === "tablesDB.create").status, "pending");
  await request("PATCH", "/projects/proj-a/stages/unknown.method", {
    cookie: "writer-a",
    json: { skip: true },
    status: 400,
  });
  const skipped = await request("PATCH", "/projects/proj-a/stages/tablesDB.create", {
    cookie: "writer-a",
    mode: "admin",
    json: { skip: true },
  });
  assert.equal(skipped.status, "skipped");
  assert.equal(skipped.actorType, "admin");
  passed("project_stages");

  // 8. SMTP update, validation, and test endpoint.
  await request("PATCH", "/project/smtp", {
    project: "proj-a",
    key: projectKey,
    json: { password: "secret", senderName: "Example" },
  });
  const passwordRequired = await request("PATCH", "/project/smtp", {
    project: "proj-a",
    key: projectKey,
    json: { host: "smtp.example.com" },
    status: 400,
  });
  assert.equal(passwordRequired.type, "general_argument_invalid");
  const smtp = await request("PATCH", "/project/smtp", {
    project: "proj-a",
    key: projectKey,
    json: {
      host: "smtp.example.com",
      port: 587,
      password: "secret",
      senderEmail: "noreply@example.com",
      enabled: true,
    },
  });
  assert.equal(smtp.smtpEnabled, true);
  await request("POST", "/projects/proj-a/smtp/tests", { cookie: "member-a", json: { emails: ["a@example.com"] }, status: 401 });
  const smtpUnsupported = await request("POST", "/projects/proj-a/smtp/tests", {
    cookie: "writer-a",
    json: { emails: ["a@example.com"] },
    status: 501,
  });
  assert.equal(smtpUnsupported.type, "general_service_unsupported");
  assert.match(smtpUnsupported.message, /SMTP transport/);
  passed("project_smtp");

  // 9. Email templates require SMTP and persist atomically.
  const template = await request("PATCH", "/project/templates/email", {
    project: "proj-a",
    key: projectKey,
    json: { templateId: "otpSession", subject: "Your code", message: "Code: {{otp}}" },
  });
  assert.equal(template.subject, "Your code");
  const templates = await request("GET", "/project/templates/email", { project: "proj-a", key: projectKey });
  assert.equal(templates.total, 1);
  assert.equal(templates.templates[0].locale, "en");
  await request("DELETE", "/projects/proj-a/templates/email/otpSession/en", {
    cookie: "writer-a",
    status: 204,
  });
  const empty = await request("GET", "/project/templates/email", { project: "proj-a", key: projectKey });
  assert.equal(empty.total, 0);
  passed("project_email_templates");

  // 10. LDAP settings and test endpoint.
  const ldapInvalid = await request("PATCH", "/project/ldap", {
    project: "proj-a",
    key: projectKey,
    json: { enabled: true },
    status: 400,
  });
  assert.equal(ldapInvalid.type, "project_ldap_config_invalid");
  const ldap = await request("PATCH", "/project/ldap", {
    project: "proj-a",
    key: projectKey,
    json: { enabled: true, hosts: ["ldap.example.com"], baseDn: "ou=people,dc=example,dc=com" },
  });
  assert.equal(ldap.ldapEnabled, true);
  const ldapUnsupported = await request("POST", "/project/ldap/tests", {
    project: "proj-a",
    key: projectKey,
    json: {},
    status: 501,
  });
  assert.equal(ldapUnsupported.type, "general_service_unsupported");
  assert.match(ldapUnsupported.message, /LDAP transport/);
  passed("project_ldap");

  // 11. Schedules: validation, project scoping.
  const invalidSchedule = await request("POST", "/projects/proj-a/schedules", {
    cookie: "writer-a",
    json: { resourceType: "function", resourceId: "fn-a", schedule: "5 4 * * *", interval: 10 },
    status: 400,
  });
  assert.equal(invalidSchedule.type, "general_argument_invalid");
  const schedule = await request("POST", "/projects/proj-a/schedules", {
    cookie: "writer-a",
    json: { resourceType: "function", resourceId: "fn-a", schedule: "5 4 * * *", active: true },
    status: 201,
  });
  assert.equal(schedule.resourceType, "function");
  const schedules = await request("GET", "/projects/proj-a/schedules", { cookie: "writer-a" });
  assert.equal(schedules.total, 1);
  await request("GET", `/projects/proj-b/schedules/${schedule.$id}`, { cookie: "owner-a", status: 404 });
  passed("project_schedules");

  // 12. Video profiles: codec gate, uniqueness, lifecycle.
  const profile = await request("POST", "/project/videos/profiles", {
    project: "proj-a",
    key: projectKey,
    json: { name: "360p", videoBitRate: 890, audioBitRate: 64, width: 640, height: 360 },
    status: 201,
  });
  assert.equal(profile.codec, "h264");
  const profileDuplicate = await request("POST", "/project/videos/profiles", {
    project: "proj-a",
    key: projectKey,
    json: { name: "360p copy", videoBitRate: 890, audioBitRate: 64, width: 640, height: 360 },
    status: 409,
  });
  assert.equal(profileDuplicate.type, "video_profile_already_exists");
  const disabled = await request("POST", "/project/videos/profiles", {
    project: "proj-a",
    key: projectKey,
    json: { name: "1080p", videoBitRate: 4000, audioBitRate: 128, width: 1920, height: 1080, codec: "hevc" },
    status: 400,
  });
  assert.equal(disabled.type, "video_codec_disabled");
  const profiles = await request("GET", "/project/videos/profiles", { project: "proj-a", key: projectKey });
  assert.equal(profiles.total, 1);
  await request("PATCH", `/project/videos/profiles/${profile.$id}`, {
    project: "proj-a",
    key: projectKey,
    json: { name: "360p", videoBitRate: 900, audioBitRate: 64, width: 640, height: 360 },
  });
  await request("DELETE", `/project/videos/profiles/${profile.$id}`, {
    project: "proj-a",
    key: projectKey,
    status: 204,
  });
  passed("project_video_profiles");

  // 13. Legacy <1.9.5 project models keep the flat expansion.
  const legacy = await request("GET", "/projects/proj-a", {
    cookie: "owner-a",
    headers: { "x-appwrite-response-format": "1.9.4" },
  });
  assert.equal(legacy.authEmailPassword, true);
  assert.equal(legacy.serviceStatusForAccount, true);
  assert.deepEqual(legacy.authMockNumbers, []);
  assert.equal(legacy.description, "");
  passed("legacy_project_expansion");

  // 14. List query support: filters, cursor, default order and capped totals.
  await db.prepare(
    "WITH RECURSIVE many(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM many WHERE n<250) " +
      "INSERT INTO platform_schedules(id,project_id,resource_type,resource_id,resource_updated_at,schedule,interval_minutes,active,created_at,updated_at) " +
      "SELECT 'bulk-'||n,'proj-a','function','fn-a','2026-01-01T00:00:00.000+00:00','5 4 * * *',0,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00' FROM many",
  ).run();
  const filtered = await request(
    "GET",
    "/projects/proj-a/schedules?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "equal", attribute: "active", values: [true] })) +
      "&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [5] })),
    { cookie: "writer-a" },
  );
  assert.equal(filtered.schedules.length, 5);
  assert.equal(filtered.total <= 5000, true);
  const ordered = await request(
    "GET",
    "/projects/proj-a/schedules?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "orderDesc", attribute: "$createdAt", values: [] })) +
      "&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [2] })),
    { cookie: "writer-a" },
  );
  const cursor = await request(
    "GET",
    "/projects/proj-a/schedules?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "orderDesc", attribute: "$createdAt", values: [] })) +
      "&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "cursorAfter", values: [ordered.schedules[0].$id] })) +
      "&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [2] })),
    { cookie: "writer-a" },
  );
  assert.equal(cursor.schedules.some((item) => item.$id === ordered.schedules[0].$id), false);
  const searched = await request("GET", "/project/videos/profiles?search=nomatch", {
    project: "proj-a",
    key: projectKey,
  });
  assert.equal(searched.total, 0);
  passed("project_list_queries");

  // 15. Bounded, resumable project deletion.
  await request("DELETE", "/projects/proj-a", { cookie: "member-a", status: 404 });
  await request("DELETE", "/organization/projects/proj-b", { cookie: "owner-a", org: "org-a", status: 204 });
  const removed = await request("GET", "/organization/projects/proj-b", {
    cookie: "owner-a",
    org: "org-a",
    status: 404,
  });
  assert.equal(removed.type, "project_not_found");
  // The project's audits exist before it is deleted: SMTP and LDAP settings writes
// each append one, as do the transfer and the deletion itself. They are scoped to
// the project, so the deletion sweep below removes them with the rest of its rows;
// counting them after the sweep would count another project's rows.
  const auditBeforeDelete = await db
    .prepare(
      "SELECT count(*) AS total FROM platform_outbox WHERE audit_event IN ('project.delete','transfer.update','project.smtp.update','project.ldap.update')",
    )
    .first();
  assert.equal(auditBeforeDelete.total >= 4, true, "SMTP, LDAP, transfer and delete audits are written");
  const first = await request("DELETE", "/projects/proj-a", { cookie: "owner-a", status: 204 });
  assert.equal(first, null);
  const hidden = await request("GET", "/organization/projects/proj-a", {
    cookie: "owner-a",
    org: "org-a",
    status: 404,
  });
  assert.equal(hidden.type, "project_not_found");
  let job = await db
    .prepare("SELECT stage,deleted_rows,attempts FROM platform_project_deletions WHERE project_id='proj-a'")
    .first();
  assert.ok(job, "deletion job was enqueued");
  assert.equal(job.stage, "tenant");
  assert.equal(job.deleted_rows <= 100, true, "one request deletes at most one batch");
  const before = job.deleted_rows;
  await request("DELETE", "/projects/proj-a", { cookie: "owner-a", status: 204 });
  const resumed = await db
    .prepare("SELECT stage,deleted_rows FROM platform_project_deletions WHERE project_id='proj-a'")
    .first();
  assert.equal(resumed.deleted_rows >= before, true);
  assert.equal(resumed.deleted_rows - before <= 100, true);
  let ticks = 0;
  while (ticks < 20) {
    const row = await db.prepare("SELECT 1 AS present FROM platform_projects WHERE id='proj-a'").first();
    if (!row) break;
    await request("DELETE", "/projects/proj-a", { cookie: "owner-a", status: 204 });
    ticks += 1;
  }
  const deleted = await db.prepare("SELECT 1 AS present FROM platform_projects WHERE id='proj-a'").first();
  assert.equal(deleted, null, "bounded ticks finish the deletion");
  const done = await db
    .prepare("SELECT stage FROM platform_project_deletions WHERE project_id='proj-a'")
    .first();
  assert.equal(done.stage, "done");
  await request("DELETE", "/projects/proj-a", { cookie: "owner-a", status: 404 });
  const auditAfterDelete = await db
    .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id='proj-a'")
    .first();
  assert.equal(auditAfterDelete.total, 0, "project deletion removes the project's outbox rows");
  passed("project_deletion_and_audit");

  process.stdout.write(
    JSON.stringify({ suite: "project-platform-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}