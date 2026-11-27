// Usage:
//   node crates/fullboard/migration/fixtures/project-routes-proof.mjs \
//     crates/fullboard/worker/build /tmp/project-routes-proof-data
//
// Covers the 29 declarations (17 primary routes and 12 aliases) of the
// project-settings families that the registry reported as discovered: mock
// phones, email templates, LDAP, SMTP and video profiles, including every
// `/v1/projects/:projectId` alias.
//
// The proof drives the real Worker bundle with Miniflare and a fresh D1 state.
// It asserts success, validation errors, project isolation, scope refusals and
// the documented 501 for the two routes that need a raw network transport
// (SMTP and LDAP tests). SMTP/LDAP configuration is stored without dialling:
// the Worker runtime has no SMTP client or LDAP bind, so the reference's
// enable-time validation cannot run; the test routes refuse instead of
// reporting a false success.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-routes-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "project-routes-proof:" + scenario, status: "passed" });
  process.stdout.write("ok " + scenario + "\n");
};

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
    queueProducers: { EVENTS: "project-routes-events" },
    queueConsumers: { "project-routes-events": { maxBatchSize: 50, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-project-routes-key",
    },
  }),
);

const digest = (secret) => createHash("sha256").update(secret).digest("hex");
const cookie = (id) =>
  "a_session_console=" + Buffer.from(JSON.stringify({ id, secret: "synthetic-session-" + id })).toString("base64");

const FULL_KEY = "standard_project_routes_full_key";
const READ_KEY = "standard_project_routes_read_key";
const WRITE_KEY = "standard_project_routes_write_key";
const OTHER_KEY = "standard_project_routes_other_key";
const FULL = [
  "mocks.read",
  "mocks.write",
  "templates.read",
  "templates.write",
  "project.ldap.write",
  "project.write",
  "project.videos.profiles.read",
  "project.videos.profiles.write",
  "project.oauth2.read",
  "project.oauth2.write",
];

const matrix = new Map();
const exercise = (declaration) => matrix.set(declaration, (matrix.get(declaration) || 0) + 1);

async function request(
  method,
  path,
  { json, cookie: session, key, mode, headers: extra, status = 200, project = "console", declaration } = {},
) {
  if (declaration) exercise(declaration);
  const headers = { "x-appwrite-project": project, ...(extra || {}) };
  if (session) headers.cookie = cookie(session);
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

const admin = (opts = {}) => ({ project: "proj-a", mode: "admin", cookie: "owner-a", ...opts });
const fullKey = (opts = {}) => ({ project: "proj-a", key: FULL_KEY, ...opts });
const query = (method, values, attribute = "") =>
  "queries%5B%5D=" + encodeURIComponent(JSON.stringify({ method, attribute, values }));

function sqliteFile(root) {
  const found = [];
  const visit = (directory) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const path = resolve(directory, entry.name);
      if (entry.isDirectory()) visit(path);
      else if (entry.isFile() && entry.name.endsWith(".sqlite")) found.push(path);
    }
  };
  visit(root);
  return (
    found.find((path) => path.includes("/d1/") && !path.endsWith("metadata.sqlite")) ||
    found.find((path) => path.includes("/d1/")) ||
    found[0] ||
    null
  );
}

let db;
try {
  // Apply the real migrations to the D1 file, then let the Worker read it.
  const probe = await runtime.getD1Database("PLATFORM");
  await probe.prepare("SELECT 1 AS one").first();
  const file = sqliteFile(resolve(dataDirectory));
  assert.ok(file, "Miniflare created a D1 sqlite database");
  const local = new DatabaseSync(file);
  local.exec("PRAGMA foreign_keys=ON;");
  for (const migration of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    try {
      local.exec(readFileSync(resolve(migrations, migration), "utf8"));
    } catch (error) {
      throw new Error(`${migration}: ${error}`);
    }
  }
  local.close();

  db = await runtime.getD1Database("PLATFORM");
  await db.batch([
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES" +
        "('console','owner-a',1,0,1,'{}','{}'),('console','developer-a',1,0,1,'{}','{}')," +
        "('console','member-a',1,0,1,'{}','{}'),('console','owner-b',1,0,1,'{}','{}')",
    ),
    db.prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES" +
        "('console','owner-a','s-owner-a',?,?,?,1)," +
        "('console','developer-a','s-developer-a',?,?,?,1)," +
        "('console','member-a','s-member-a',?,?,?,1)," +
        "('console','owner-b','s-owner-b',?,?,?,1)",
    ).bind(
      digest("synthetic-session-owner-a"),
      Date.now(),
      Date.now() + 86_400_000,
      digest("synthetic-session-developer-a"),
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
        "('console','m-developer-a','org-a','developer-a',?,1,'2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00','2026-01-01T00:00:00.000+00:00')," +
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
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)",
    ).bind("proj-a", "full", digest(FULL_KEY), JSON.stringify(FULL), "{}"),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)",
    ).bind(
      "proj-a",
      "read",
      digest(READ_KEY),
      JSON.stringify(["mocks.read", "templates.read", "project.videos.profiles.read", "project.oauth2.read"]),
      "{}",
    ),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)",
    ).bind(
      "proj-a",
      "write",
      digest(WRITE_KEY),
      JSON.stringify([
        "mocks.write",
        "templates.write",
        "project.ldap.write",
        "project.write",
        "project.videos.profiles.write",
        "project.oauth2.write",
      ]),
      "{}",
    ),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES(?,?,?,?,?)",
    ).bind("proj-b", "full", digest(OTHER_KEY), JSON.stringify(FULL), "{}"),
  ]);

  // Mock phones: CRUD, validation, list projection, scopes and isolation.
  const number = "+12025550123";
  const created = await request("POST", "/project/mock-phones", {
    ...admin(),
    json: { number, otp: "123456" },
    status: 201,
    declaration: "POST /v1/project/mock-phones",
  });
  assert.equal(created.number, number);
  assert.equal(created.otp, "123456");
  assert.match(created.$createdAt, /^\d{4}-\d{2}-\d{2}T/);
  assert.match(created.$updatedAt, /^\d{4}-\d{2}-\d{2}T/);
  await request("POST", "/project/mock-phones", {
    ...fullKey(),
    json: { number, otp: "654321" },
    status: 409,
    declaration: "POST /v1/project/mock-phones",
  }).then((body) => assert.equal(body.type, "mock_number_already_exists"));
  for (const otp of ["123", "1234567", "abc123"]) {
    await request("POST", "/project/mock-phones", {
      ...admin(),
      json: { number: "+12025550124", otp },
      status: 400,
      declaration: "POST /v1/project/mock-phones",
    });
  }
  await request("POST", "/project/mock-phones", {
    ...admin(),
    json: { number: "12025550125", otp: "123456" },
    status: 400,
    declaration: "POST /v1/project/mock-phones",
  });
  const listed = await request("GET", "/project/mock-phones", {
    ...fullKey(),
    declaration: "GET /v1/project/mock-phones",
  });
  assert.equal(listed.total, 1);
  assert.equal(listed.mockNumbers[0].number, number);
  const limited = await request("GET", "/project/mock-phones?" + query("limit", [1]), {
    ...fullKey(),
    declaration: "GET /v1/project/mock-phones",
  });
  assert.equal(limited.mockNumbers.length, 1);
  assert.equal(limited.total, 1);
  const withoutTotal = await request("GET", "/project/mock-phones?total=false", {
    ...fullKey(),
    declaration: "GET /v1/project/mock-phones",
  });
  assert.equal(withoutTotal.total, 0);
  const fetched = await request("GET", `/project/mock-phones/${number}`, {
    ...fullKey(),
    declaration: "GET /v1/project/mock-phones/:number",
  });
  assert.equal(fetched.otp, "123456");
  await request("GET", "/project/mock-phones/+12025550999", {
    ...fullKey(),
    status: 404,
    declaration: "GET /v1/project/mock-phones/:number",
  }).then((body) => assert.equal(body.type, "mock_number_not_found"));
  await request("GET", "/project/mock-phones/not-a-phone", {
    ...fullKey(),
    status: 400,
    declaration: "GET /v1/project/mock-phones/:number",
  });
  const updated = await request("PUT", `/project/mock-phones/${number}`, {
    ...admin(),
    json: { otp: "222222" },
    declaration: "PUT /v1/project/mock-phones/:number",
  });
  assert.equal(updated.otp, "222222");
  assert.equal(updated.$createdAt, created.$createdAt);
  await request("PUT", "/project/mock-phones/+12025550999", {
    ...admin(),
    json: { otp: "222222" },
    status: 404,
    declaration: "PUT /v1/project/mock-phones/:number",
  });
  await request("PUT", `/project/mock-phones/${number}`, {
    ...admin(),
    json: { otp: "abc123" },
    status: 400,
    declaration: "PUT /v1/project/mock-phones/:number",
  });
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    key: READ_KEY,
    declaration: "GET /v1/project/mock-phones",
  });
  await request("POST", "/project/mock-phones", {
    project: "proj-a",
    key: READ_KEY,
    json: { number: "+12025550126", otp: "123456" },
    status: 401,
    declaration: "POST /v1/project/mock-phones",
  }).then((body) => assert.equal(body.type, "general_unauthorized_scope"));
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    key: WRITE_KEY,
    status: 401,
    declaration: "GET /v1/project/mock-phones",
  }).then((body) => {
    assert.equal(body.type, "general_unauthorized_scope");
    assert.match(body.message, /mocks\.read/);
  });
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    key: OTHER_KEY,
    status: 401,
    declaration: "GET /v1/project/mock-phones",
  });
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    mode: "admin",
    cookie: "member-a",
    status: 404,
    declaration: "GET /v1/project/mock-phones",
  }).then((body) => assert.equal(body.type, "project_not_found"));
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    mode: "admin",
    cookie: "owner-b",
    status: 401,
    declaration: "GET /v1/project/mock-phones",
  });
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    mode: "admin",
    cookie: "developer-a",
    declaration: "GET /v1/project/mock-phones",
  });
  await request("GET", "/project/mock-phones", {
    project: "proj-a",
    status: 401,
    declaration: "GET /v1/project/mock-phones",
  });
  await request("DELETE", `/project/mock-phones/${number}`, {
    ...admin(),
    status: 204,
    declaration: "DELETE /v1/project/mock-phones/:number",
  });
  await request("DELETE", `/project/mock-phones/${number}`, {
    ...admin(),
    status: 404,
    declaration: "DELETE /v1/project/mock-phones/:number",
  });
  passed("mock_phones_crud_validation_isolation_scope");

  // SMTP: storage, merge, password guard, aliases and the transport refusal.
  await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { enabled: true },
    status: 400,
    declaration: "PATCH /v1/project/smtp",
  }).then((body) => {
    assert.equal(body.type, "general_argument_invalid");
    // The Worker relay requires a sender identity, so the first missing field
    // it names is senderEmail, not the reference's host (see project-smtp-proof).
    assert.match(body.message, /senderEmail/);
  });
  const smtp = await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: {
      host: "smtp.example.com",
      port: 587,
      username: "mailer",
      senderEmail: "mail@example.com",
      senderName: "Project A",
      replyToEmail: "reply@example.com",
      replyToName: "Support",
      secure: "tls",
      enabled: true,
    },
    declaration: "PATCH /v1/project/smtp",
  });
  assert.equal(smtp.smtpEnabled, true);
  assert.equal(smtp.smtpPort, 587);
  assert.equal(smtp.smtpSenderEmail, "mail@example.com");
  assert.equal(smtp.smtpSecure, "tls");
  assert.equal(smtp.smtpPassword, "");
  const smtpPassword = await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { password: "smtp-secret" },
    declaration: "PATCH /v1/project/smtp",
  });
  assert.equal(smtpPassword.smtpHost, "smtp.example.com");
  assert.equal(smtpPassword.smtpPassword, "");
  await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { host: "other.example.com" },
    status: 400,
    declaration: "PATCH /v1/project/smtp",
  }).then((body) => assert.match(body.message, /password/));
  await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { secure: "bogus" },
    status: 400,
    declaration: "PATCH /v1/project/smtp",
  });
  await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { senderEmail: "not-an-email" },
    status: 400,
    declaration: "PATCH /v1/project/smtp",
  });
  const smtpAlias = await request("PATCH", "/projects/proj-a/smtp", {
    ...admin(),
    json: { username: "renamed" },
    declaration: "PATCH /v1/projects/:projectId/smtp",
  });
  assert.equal(smtpAlias.smtpUsername, "renamed");
  await request("PATCH", "/project/smtp", {
    project: "proj-a",
    key: READ_KEY,
    json: { username: "nope" },
    status: 401,
    declaration: "PATCH /v1/project/smtp",
  }).then((body) => assert.match(body.message, /project\.write/));
  await request("POST", "/project/smtp/tests", {
    ...fullKey(),
    json: { emails: ["recipient@example.com"] },
    status: 501,
    declaration: "POST /v1/project/smtp/tests",
  }).then((body) => {
    assert.equal(body.type, "general_service_unsupported");
    assert.match(body.message, /SMTP transport/);
  });
  await request("POST", "/projects/proj-a/smtp/tests", {
    ...admin(),
    json: { emails: ["recipient@example.com"] },
    status: 501,
    declaration: "POST /v1/projects/:projectId/smtp/tests",
  });
  await request("POST", "/project/smtp/tests", {
    ...fullKey(),
    json: { emails: [] },
    status: 400,
    declaration: "POST /v1/project/smtp/tests",
  });
  await request("POST", "/project/smtp/tests", {
    ...fullKey(),
    json: { emails: Array.from({ length: 11 }, (_, index) => `person${index}@example.com`) },
    status: 400,
    declaration: "POST /v1/project/smtp/tests",
  });
  passed("smtp_storage_validation_alias_scope_unsupported");

  // Email templates: SMTP prerequisite, required fields, locales and aliases.
  await request("PATCH", "/project/templates/email", {
    ...fullKey(),
    json: { templateId: "unknown", locale: "en", subject: "Verify", message: "Hello" },
    status: 400,
    declaration: "PATCH /v1/project/templates/email",
  });
  await request("PATCH", "/project/templates/email", {
    ...fullKey(),
    json: { locale: "en", subject: "Verify", message: "Hello" },
    status: 400,
    declaration: "PATCH /v1/project/templates/email",
  });
  await request("PATCH", "/project/templates/email", {
    ...fullKey(),
    json: { templateId: "verification", locale: "en", subject: "Verify" },
    status: 400,
    declaration: "PATCH /v1/project/templates/email",
  });
  const template = await request("PATCH", "/project/templates/email", {
    ...fullKey(),
    json: {
      templateId: "verification",
      locale: "en",
      subject: "Verify your account",
      message: "Hello {{name}}",
      senderName: "Project A",
      senderEmail: "mail@example.com",
      replyToEmail: "reply@example.com",
      replyToName: "Support",
    },
    declaration: "PATCH /v1/project/templates/email",
  });
  assert.equal(template.templateId, "verification");
  assert.equal(template.locale, "en");
  assert.equal(template.subject, "Verify your account");
  assert.equal(template.senderEmail, "mail@example.com");
  const templates = await request("GET", "/project/templates/email", {
    ...fullKey(),
    declaration: "GET /v1/project/templates/email",
  });
  assert.equal(templates.total, 1);
  assert.equal(templates.templates[0].templateId, "verification");
  const templatePage = await request("GET", "/project/templates/email?" + query("limit", [1]), {
    ...fullKey(),
    declaration: "GET /v1/project/templates/email",
  });
  assert.equal(templatePage.templates.length, 1);
  const templateNoTotal = await request("GET", "/project/templates/email?total=false", {
    ...fullKey(),
    declaration: "GET /v1/project/templates/email",
  });
  assert.equal(templateNoTotal.total, 0);
  const fetchedTemplate = await request("GET", "/project/templates/email/verification", {
    ...fullKey(),
    declaration: "GET /v1/project/templates/email/:templateId",
  });
  assert.equal(fetchedTemplate.subject, "Verify your account");
  const fetchedAlias = await request("GET", "/projects/proj-a/templates/email/verification/en", {
    ...admin(),
    declaration: "GET /v1/projects/:projectId/templates/email/:templateId/:locale",
  });
  assert.equal(fetchedAlias.message, "Hello {{name}}");
  await request("GET", "/project/templates/email/unknown", {
    ...fullKey(),
    status: 400,
    declaration: "GET /v1/project/templates/email/:templateId",
  });
  await request("GET", "/project/templates/email/verification?locale=en_us", {
    ...fullKey(),
    status: 400,
    declaration: "GET /v1/project/templates/email/:templateId",
  });
  const templateAlias = await request("PATCH", "/projects/proj-a/templates/email/verification/en", {
    ...admin(),
    json: { subject: "Alias subject" },
    declaration: "PATCH /v1/projects/:projectId/templates/email/:templateId/:locale",
  });
  assert.equal(templateAlias.subject, "Alias subject");
  const templateBodyAlias = await request("PATCH", "/projects/proj-a/templates/email", {
    ...admin(),
    json: { templateId: "otpSession", locale: "en", subject: "Your code", message: "{{code}}" },
    declaration: "PATCH /v1/projects/:projectId/templates/email",
  });
  assert.equal(templateBodyAlias.templateId, "otpSession");
  await request("PATCH", "/project/templates/email", {
    project: "proj-a",
    key: READ_KEY,
    json: { templateId: "verification", subject: "Nope" },
    status: 401,
    declaration: "PATCH /v1/project/templates/email",
  }).then((body) => assert.match(body.message, /templates\.write/));
  await request("GET", "/project/templates/email", {
    project: "proj-a",
    key: WRITE_KEY,
    status: 401,
    declaration: "GET /v1/project/templates/email",
  }).then((body) => assert.match(body.message, /templates\.read/));
  await request("PATCH", "/project/smtp", {
    ...fullKey(),
    json: { enabled: false },
    declaration: "PATCH /v1/project/smtp",
  });
  await request("PATCH", "/project/templates/email", {
    ...fullKey(),
    json: { templateId: "verification", locale: "en", subject: "Nope", message: "Nope" },
    status: 400,
    declaration: "PATCH /v1/project/templates/email",
  }).then((body) => assert.match(body.message, /SMTP must be enabled/));
  passed("email_templates_storage_validation_alias_scope");

  // Project OAuth2 settings: the provider catalogue and a stored provider
  // without dialling a provider (enable is false, so no verification runs).
  const providers = await request("GET", "/project/oauth2", { ...fullKey() });
  assert.equal(providers.total >= 50, true);
  assert.equal(providers.providers.some((provider) => provider.$id === "github"), true);
  const provider = await request("GET", "/project/oauth2/github", { ...fullKey() });
  assert.equal(provider.$id, "github");
  assert.equal(provider.clientSecret, "");
  const configured = await request("PATCH", "/project/oauth2/github", {
    ...fullKey(),
    json: { clientId: "gh-client", clientSecret: "gh-secret", enabled: false },
  });
  assert.equal(configured.$id, "github");
  assert.equal(configured.clientId, "gh-client");
  assert.equal(configured.clientSecret, "");
  await request("PATCH", "/project/oauth2/github", {
    project: "proj-a",
    key: READ_KEY,
    json: { clientId: "nope" },
    status: 401,
  }).then((body) => assert.match(body.message, /project\.oauth2\.write/));
  await request("GET", "/project/oauth2", {
    project: "proj-a",
    key: WRITE_KEY,
    status: 401,
  }).then((body) => assert.match(body.message, /project\.oauth2\.read/));
  passed("project_oauth2_catalogue_storage_scope");

  // The legacy `PATCH /v1/projects/:projectId/oauth2` answers with the `< 1.9.5`
  // V26 project expansion. Its embedded key secrets follow the caller's scopes
  // (`$request->getScopes()` in V26::parseKey), not the route scope: a console
  // owner holds `keys.write` through its role, so the secret is shown.
  const legacyKey = await request("POST", "/project/keys", {
    ...admin(),
    json: { keyId: "legacy-oauth2", name: "Legacy OAuth2", scopes: ["project.read"], expire: null },
    status: 201,
  });
  assert.equal(typeof legacyKey.secret, "string");
  assert.notEqual(legacyKey.secret, "");
  const legacyOAuth = await request("PATCH", "/projects/proj-a/oauth2", {
    cookie: "owner-a",
    headers: { "x-appwrite-response-format": "1.9.4" },
    json: { provider: "github", appId: "gh-legacy-client", enabled: false },
  });
  assert.equal(legacyOAuth.$id, "proj-a");
  const embedded = legacyOAuth.keys.find((key) => key.$id === "legacy-oauth2");
  assert.ok(embedded, "the legacy expansion embeds the project keys");
  assert.equal(embedded.secret, legacyKey.secret, "a console owner sees key secrets in the legacy expansion");
  passed("project_oauth2_legacy_update_shows_key_secrets_to_a_console_owner");

  // shared/api.php refuses a console user outside the project's organization
  // with 401 user_unauthorized before the legacy route runs.
  await request("PATCH", "/projects/proj-a/oauth2", {
    cookie: "owner-b",
    headers: { "x-appwrite-response-format": "1.9.4" },
    json: { provider: "github", appId: "gh-foreign-client", enabled: true },
    status: 401,
  }).then((body) => assert.equal(body.type, "user_unauthorized"));
  passed("project_oauth2_legacy_update_refuses_another_organization");

  // LDAP: required fields, merge/defaults, guards, aliases and the 501 test.
  await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { enabled: true },
    status: 400,
    declaration: "PATCH /v1/project/ldap",
  }).then((body) => assert.equal(body.type, "project_ldap_config_invalid"));
  const ldap = await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { hosts: ["ldap.example.com"], baseDn: "dc=example,dc=com" },
    declaration: "PATCH /v1/project/ldap",
  });
  assert.deepEqual(ldap.ldapHosts, ["ldap.example.com"]);
  assert.equal(ldap.ldapPort, 636);
  assert.equal(ldap.ldapEncryption, "ldaps");
  assert.equal(ldap.ldapVerification, true);
  assert.equal(ldap.ldapTimeout, 10);
  assert.equal(ldap.ldapUserFilter, "(uid={username})");
  assert.equal(ldap.ldapEnabled, false);
  const ldapStartTls = await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { encryption: "starttls" },
    declaration: "PATCH /v1/project/ldap",
  });
  assert.equal(ldapStartTls.ldapPort, 389);
  await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { userFilter: "(cn=bob)" },
    status: 400,
    declaration: "PATCH /v1/project/ldap",
  }).then((body) => assert.match(body.message, /username/));
  await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { certificate: "not a pem" },
    status: 400,
    declaration: "PATCH /v1/project/ldap",
  });
  await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { bindPassword: "directory-secret", bindDn: "cn=service,dc=example,dc=com" },
    declaration: "PATCH /v1/project/ldap",
  });
  await request("PATCH", "/project/ldap", {
    ...fullKey(),
    json: { hosts: ["ldap2.example.com"] },
    status: 400,
    declaration: "PATCH /v1/project/ldap",
  }).then((body) => assert.match(body.message, /bindPassword/));
  const ldapAlias = await request("PATCH", "/projects/proj-a/ldap", {
    ...admin(),
    json: { timeout: 5, enabled: false },
    declaration: "PATCH /v1/projects/:projectId/ldap",
  });
  assert.equal(ldapAlias.ldapTimeout, 5);
  await request("PATCH", "/project/ldap", {
    project: "proj-a",
    key: READ_KEY,
    json: { timeout: 5 },
    status: 401,
    declaration: "PATCH /v1/project/ldap",
  }).then((body) => assert.match(body.message, /project\.ldap\.write/));
  await request("POST", "/project/ldap/tests", {
    ...fullKey(),
    json: { username: "", password: "" },
    status: 501,
    declaration: "POST /v1/project/ldap/tests",
  }).then((body) => {
    assert.equal(body.type, "general_service_unsupported");
    assert.match(body.message, /LDAP transport/);
  });
  await request("POST", "/projects/proj-a/ldap/tests", {
    ...admin(),
    json: {},
    status: 501,
    declaration: "POST /v1/projects/:projectId/ldap/tests",
  });
  passed("ldap_storage_validation_alias_scope_unsupported");

  // Video profiles: CRUD, uniqueness, codec gate, cursor and every alias.
  const profileBody = { name: "360p", videoBitRate: 890, audioBitRate: 64, width: 640, height: 360 };
  const profile = await request("POST", "/project/videos/profiles", {
    ...admin(),
    json: profileBody,
    status: 201,
    declaration: "POST /v1/project/videos/profiles",
  });
  assert.equal(profile.name, "360p");
  assert.equal(profile.codec, "h264");
  assert.equal(profile.width, 640);
  assert.match(profile.$id, /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,35}$/);
  await request("POST", "/project/videos/profiles", {
    ...fullKey(),
    json: profileBody,
    status: 409,
    declaration: "POST /v1/project/videos/profiles",
  }).then((body) => assert.equal(body.type, "video_profile_already_exists"));
  await request("POST", "/project/videos/profiles", {
    ...fullKey(),
    json: { ...profileBody, name: "HEVC", codec: "hevc" },
    status: 400,
    declaration: "POST /v1/project/videos/profiles",
  }).then((body) => assert.equal(body.type, "video_codec_disabled"));
  await request("POST", "/project/videos/profiles", {
    ...fullKey(),
    json: { ...profileBody, name: "Tiny", width: 8 },
    status: 400,
    declaration: "POST /v1/project/videos/profiles",
  });
  await request("POST", "/project/videos/profiles", {
    ...fullKey(),
    json: { ...profileBody, name: "", width: 640 },
    status: 400,
    declaration: "POST /v1/project/videos/profiles",
  });
  const profiles = await request("GET", "/project/videos/profiles", {
    ...fullKey(),
    declaration: "GET /v1/project/videos/profiles",
  });
  assert.equal(profiles.total, 1);
  assert.equal(profiles.profiles[0].$id, profile.$id);
  const profilesRead = await request("GET", "/project/videos/profiles", {
    project: "proj-a",
    key: READ_KEY,
    declaration: "GET /v1/project/videos/profiles",
  });
  assert.equal(profilesRead.total, 1);
  await request("GET", "/project/videos/profiles?codec=hevc", {
    ...fullKey(),
    status: 400,
    declaration: "GET /v1/project/videos/profiles",
  });
  await request("GET", "/project/videos/profiles?total=false", {
    ...fullKey(),
    declaration: "GET /v1/project/videos/profiles",
  }).then((body) => assert.equal(body.total, 0));
  await request("GET", "/project/videos/profiles?search=nomatch", {
    ...fullKey(),
    declaration: "GET /v1/project/videos/profiles",
  }).then((body) => assert.equal(body.total, 0));
  await request("GET", "/project/videos/profiles?" + query("cursorAfter", ["missing"]), {
    ...fullKey(),
    status: 400,
    declaration: "GET /v1/project/videos/profiles",
  }).then((body) => assert.equal(body.type, "general_cursor_not_found"));
  const listedAlias = await request("GET", "/projects/proj-a/videos/profiles", {
    ...admin(),
    declaration: "GET /v1/projects/:projectId/videos/profiles",
  });
  assert.equal(listedAlias.total, 1);
  const fetchedProfile = await request("GET", `/project/videos/profiles/${profile.$id}`, {
    ...fullKey(),
    declaration: "GET /v1/project/videos/profiles/:profileId",
  });
  assert.equal(fetchedProfile.name, "360p");
  const fetchedProfileAlias = await request("GET", `/projects/proj-a/videos/profiles/${profile.$id}`, {
    ...admin(),
    declaration: "GET /v1/projects/:projectId/videos/profiles/:profileId",
  });
  assert.equal(fetchedProfileAlias.$id, profile.$id);
  await request("GET", "/project/videos/profiles/missing", {
    ...fullKey(),
    status: 404,
    declaration: "GET /v1/project/videos/profiles/:profileId",
  }).then((body) => assert.equal(body.type, "video_profile_not_found"));
  await request("GET", "/project/videos/profiles/not!valid", {
    ...fullKey(),
    status: 404,
    declaration: "GET /v1/project/videos/profiles/:profileId",
  });
  const profileAlias = await request("PATCH", `/projects/proj-a/videos/profiles/${profile.$id}`, {
    ...admin(),
    json: { ...profileBody, name: "360p alias" },
    declaration: "PATCH /v1/projects/:projectId/videos/profiles/:profileId",
  });
  assert.equal(profileAlias.name, "360p alias");
  const updatedProfile = await request("PATCH", `/project/videos/profiles/${profile.$id}`, {
    ...fullKey(),
    json: { ...profileBody, name: "480p", width: 854, height: 480 },
    declaration: "PATCH /v1/project/videos/profiles/:profileId",
  });
  assert.equal(updatedProfile.name, "480p");
  await request("PATCH", "/project/videos/profiles/missing", {
    ...fullKey(),
    json: profileBody,
    status: 404,
    declaration: "PATCH /v1/project/videos/profiles/:profileId",
  });
  await request("POST", "/projects/proj-a/videos/profiles", {
    ...admin(),
    json: { ...profileBody, name: "Alias created", width: 1920, height: 1080 },
    status: 201,
    declaration: "POST /v1/projects/:projectId/videos/profiles",
  });
  await request("DELETE", `/project/videos/profiles/${profile.$id}`, {
    project: "proj-a",
    key: READ_KEY,
    status: 401,
    declaration: "DELETE /v1/project/videos/profiles/:profileId",
  }).then((body) => assert.match(body.message, /project\.videos\.profiles\.write/));
  await request("GET", "/project/videos/profiles", {
    project: "proj-a",
    key: WRITE_KEY,
    status: 401,
    declaration: "GET /v1/project/videos/profiles",
  }).then((body) => assert.match(body.message, /project\.videos\.profiles\.read/));
  const profilesForIsolation = await request("GET", "/project/videos/profiles", {
    project: "proj-a",
    key: OTHER_KEY,
    status: 401,
    declaration: "GET /v1/project/videos/profiles",
  });
  assert.equal(profilesForIsolation.type, "user_unauthorized");
  await request("GET", "/project/videos/profiles", {
    project: "proj-a",
    mode: "admin",
    cookie: "owner-b",
    status: 401,
    declaration: "GET /v1/project/videos/profiles",
  });
  await request("DELETE", `/projects/proj-a/videos/profiles/${profile.$id}`, {
    ...admin(),
    status: 204,
    declaration: "DELETE /v1/projects/:projectId/videos/profiles/:profileId",
  });
  await request("DELETE", `/project/videos/profiles/${profile.$id}`, {
    ...fullKey(),
    status: 404,
    declaration: "DELETE /v1/project/videos/profiles/:profileId",
  });
  passed("video_profiles_crud_validation_alias_isolation_scope");

  // Every declaration from the registry is exercised above.
  assert.equal(matrix.size, 29, `route matrix covered ${matrix.size}/29 declarations`);
  for (const [declaration, calls] of matrix) assert.ok(calls > 0, declaration + " was not called");
  process.stdout.write(
    JSON.stringify({
      suite: "project-routes-proof",
      scope: "candidate",
      status: "passed",
      declarations: matrix.size,
      primaryRoutes: 17,
      aliases: 12,
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}