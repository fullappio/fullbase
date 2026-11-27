// Mock routes proof.
//
// Exercises every `/v1/mock` route that is not an OAuth2/OIDC provider
// stand-in: the unprefixed test key, the GitHub installation callback, the
// locale translation probe and the malformed avatar fixtures. The reference
// sources are `src/Appwrite/Platform/Modules/Mock/Http/Mock/**`.
//
// Run after building the Worker, with a fresh persistence directory:
//
//   node crates/fullboard/migration/fixtures/mock-routes-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-mock-state
//
// The proof applies every D1 migration itself, seeds one project, boots the
// Worker once as production (the two mutating routes must answer
// `general_not_implemented`) and once as development on the same state.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node mock-routes-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const project = "mock-project";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "mock-routes-proof:" + scenario, status: "passed" });
const text = (bytes) => Buffer.from(bytes).toString("utf8");

// Mirrors app/config/scopes/project.php: every scope the reference puts on the
// development key.
const projectScopes = 117;
const expectedEnglish = "A mock translation for testing purposes.";
const expectedGerman = "Eine Beispielübersetzung für Testzwecke.";
const expectedFrench = "Une traduction factice à des fins de test.";
const badIcon = "<html><body>error page</body></html>";
const truncatedIcon = "89504e470d0a1a0a0000000d49484452";
const faviconPage =
  '<!DOCTYPE html>\n<html>\n<head>\n<link rel="icon" href="/v1/mock/tests/avatars/bad-icon.png" sizes="64x64">\n</head>\n<body>favicon test page</body>\n</html>';
const faviconPageTruncated =
  '<!DOCTYPE html>\n<html>\n<head>\n<link rel="icon" href="/v1/mock/tests/avatars/truncated-icon.png" sizes="64x64">\n</head>\n<body>truncated favicon test page</body>\n</html>';

function options(environment) {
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
    queueProducers: { EVENTS: "mock-routes-events" },
    queueConsumers: { "mock-routes-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_ENV: environment,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: "synthetic-mock-routes-proof-key",
    },
  });
}

// D1's `exec()` runs one statement batch per line, so a multi-line statement
// is rejected. Strip SQL comments and fold the file onto one line; SQLite then
// executes every semicolon-separated statement, including trigger bodies.
function foldSql(sql) {
  let folded = "";
  let quote = "";
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote) {
      folded += character;
      if (character === quote) {
        if (sql[index + 1] === quote) {
          folded += sql[index + 1];
          index += 1;
        } else {
          quote = "";
        }
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      folded += character;
      continue;
    }
    if (character === "-" && sql[index + 1] === "-") {
      while (index < sql.length && sql[index] !== "\n") {
        index += 1;
      }
      folded += " ";
      continue;
    }
    folded += character === "\n" || character === "\r" ? " " : character;
  }
  return folded;
}

async function migrate(db) {
  const migrations = resolve(here, "../../worker/migrations");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    await db.exec(foldSql(readFileSync(resolve(migrations, file), "utf8")));
  }
}

async function request(runtime, method, path, { headers = {}, json, body } = {}) {
  const merged = { ...headers };
  let payload = body;
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    payload = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, { method, headers: merged, body: payload });
  return {
    status: response.status,
    header: (name) => response.headers.get(name),
    bytes: new Uint8Array(await response.arrayBuffer()),
  };
}

const bodyJson = (result) => JSON.parse(text(result.bytes));
const digest = (value) => createHash("sha256").update(value).digest("hex");

async function seed(db) {
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
  ]);
}

const production = new Miniflare(options("production"));
try {
  const db = await production.getD1Database("PLATFORM");
  await migrate(db);
  await seed(db);

  const missing = await request(production, "POST", "/v1/mock/api-key-unprefixed");
  assert.equal(missing.status, 400);
  assert.equal(bodyJson(missing).message, 'Param "projectId" is not optional.');
  passed("api_key_validation_precedes_development_gate");

  const unimplemented = await request(production, "POST", "/v1/mock/api-key-unprefixed", {
    json: { projectId: project },
  });
  assert.equal(unimplemented.status, 405);
  assert.equal(bodyJson(unimplemented).type, "general_not_implemented");
  assert.equal(
    bodyJson(unimplemented).message,
    "This method was not fully implemented yet. If you believe this is a mistake, please upgrade your Appwrite server version.",
  );
  passed("api_key_requires_development");

  const callback = await request(
    production,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + project,
  );
  assert.equal(callback.status, 405);
  assert.equal(bodyJson(callback).type, "general_not_implemented");
  passed("github_callback_requires_development");

  // The read-only routes are not development-gated.
  const locale = await request(production, "GET", "/v1/mock/tests/locale");
  assert.equal(locale.status, 200);
  assert.equal(text(locale.bytes), expectedEnglish);
} finally {
  await production.dispose();
}

const runtime = new Miniflare(options("development"));
try {
  const db = await runtime.getD1Database("PLATFORM");

  // --- API key without the standard prefix ---------------------------------

  const noProject = await request(runtime, "POST", "/v1/mock/api-key-unprefixed", { json: {} });
  assert.equal(noProject.status, 400);
  assert.equal(bodyJson(noProject).message, 'Param "projectId" is not optional.');

  const invalidProject = await request(runtime, "POST", "/v1/mock/api-key-unprefixed", {
    json: { projectId: "-mock-project" },
  });
  assert.equal(invalidProject.status, 400);
  assert.equal(
    bodyJson(invalidProject).message,
    "Invalid `projectId` param: UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, " +
      "period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore",
  );

  const unknownProject = await request(runtime, "POST", "/v1/mock/api-key-unprefixed", {
    json: { projectId: "missing-project" },
  });
  assert.equal(unknownProject.status, 404);
  assert.equal(bodyJson(unknownProject).type, "project_not_found");
  assert.equal(
    bodyJson(unknownProject).message,
    "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
  );

  const wrongMethod = await request(runtime, "GET", "/v1/mock/api-key-unprefixed");
  assert.equal(wrongMethod.status, 404);
  assert.equal(bodyJson(wrongMethod).type, "general_route_not_found");

  const created = await request(runtime, "POST", "/v1/mock/api-key-unprefixed", {
    headers: { "x-appwrite-project": project },
    json: { projectId: project },
  });
  assert.equal(created.status, 201);
  assert.equal(created.header("content-type"), "application/json; charset=UTF-8");
  const key = bodyJson(created);
  assert.match(key.$id, /^[0-9a-f]{20}$/);
  assert.equal(key.name, "Outdated key");
  assert.equal(key.description, "");
  assert.equal(key.expire, "");
  assert.equal(key.accessedAt, "");
  assert.deepEqual(key.sdks, []);
  assert.equal(key.scopes.length, projectScopes);
  for (const scope of ["users.read", "keys.write", "project.read", "videos.play"]) {
    assert.ok(key.scopes.includes(scope), "missing scope " + scope);
  }
  assert.match(key.secret, /^[0-9a-f]{256}$/);
  assert.ok(!key.secret.startsWith("standard_"), "the mock key has no standard prefix");
  assert.ok(!key.secret.includes("_"), "the mock key has no prefix separator");
  // Model datetimes leave through `Model::formatDatetime()` (`DateTime::formatTz()`, `Response.php` ~684): `+00:00`.
  assert.match(key.$createdAt, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}\+00:00$/);
  assert.equal(key.$createdAt, key.$updatedAt);

  const stored = await db
    .prepare(
      "SELECT id,secret_digest,scopes,profile,sealed_secret,ephemeral FROM platform_project_keys WHERE project_id=? AND id=?",
    )
    .bind(project, key.$id)
    .first();
  assert.equal(stored.ephemeral, 0);
  assert.equal(stored.secret_digest, digest(key.secret));
  assert.notEqual(stored.sealed_secret, key.secret, "the plaintext secret is not stored");
  assert.deepEqual(JSON.parse(stored.scopes), key.scopes);
  assert.equal(JSON.parse(stored.profile).name, "Outdated key");
  passed("api_key_created_unprefixed");

  const authenticated = await request(runtime, "GET", "/v1/project", {
    headers: { "x-appwrite-project": project, "x-appwrite-key": key.secret },
  });
  assert.equal(authenticated.status, 200);
  assert.equal(bodyJson(authenticated).$id, project);
  passed("api_key_authenticates_unprefixed");

  // The regular key endpoint unseals the stored copy, so the mock secret must
  // survive the port's sealed-storage model unchanged.
  const readBack = await request(runtime, "GET", "/v1/project/keys/" + key.$id, {
    headers: { "x-appwrite-project": project, "x-appwrite-key": key.secret },
  });
  assert.equal(readBack.status, 200);
  assert.equal(bodyJson(readBack).secret, key.secret);
  passed("api_key_secret_reads_back");

  // --- GitHub installation callback ---------------------------------------

  const missingInstallation = await request(runtime, "GET", "/v1/mock/github/callback?projectId=" + project);
  assert.equal(missingInstallation.status, 400);
  assert.equal(bodyJson(missingInstallation).message, 'Param "providerInstallationId" is not optional.');

  const invalidInstallation = await request(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=-42&projectId=" + project,
  );
  assert.equal(invalidInstallation.status, 400);
  assert.match(bodyJson(invalidInstallation).message, /^Invalid `providerInstallationId` param:/);

  const missingCallbackProject = await request(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928",
  );
  assert.equal(missingCallbackProject.status, 400);
  assert.equal(bodyJson(missingCallbackProject).message, 'Param "projectId" is not optional.');

  const unknownCallbackProject = await request(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=missing-project",
  );
  assert.equal(unknownCallbackProject.status, 404);
  assert.equal(bodyJson(unknownCallbackProject).type, "project_not_found");
  assert.equal(bodyJson(unknownCallbackProject).message, "Project with the ID from state could not be found.");

  const callback = await request(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + project,
    { headers: { "x-appwrite-project": project } },
  );
  assert.equal(callback.status, 200);
  assert.equal(callback.header("content-type"), "application/json; charset=UTF-8");
  assert.match(bodyJson(callback).installationId, /^[0-9a-f]{20}$/);
  const installationId = bodyJson(callback).installationId;
  for (const table of ["platform_vcs_installations", "platform_review_installations"]) {
    const row = await db
      .prepare(`SELECT provider,provider_installation_id,organization,personal FROM ${table} WHERE project_id=? AND id=?`)
      .bind(project, installationId)
      .first();
    assert.equal(row.provider, "github");
    assert.equal(row.provider_installation_id, "42954928");
    assert.equal(row.personal, 0);
  }
  const repeated = await request(
    runtime,
    "GET",
    "/v1/mock/github/callback?providerInstallationId=42954928&projectId=" + project,
  );
  assert.equal(repeated.status, 200);
  assert.equal(bodyJson(repeated).installationId, installationId, "the callback reuses the installation");
  passed("github_callback_creates_installation");

  // --- Locale --------------------------------------------------------------

  const locale = await request(runtime, "GET", "/v1/mock/tests/locale");
  assert.equal(locale.status, 200);
  assert.equal(locale.header("content-type"), "text/html");
  assert.equal(text(locale.bytes), expectedEnglish);

  const germanHeader = await request(runtime, "GET", "/v1/mock/tests/locale", {
    headers: { "x-appwrite-locale": "de" },
  });
  assert.equal(text(germanHeader.bytes), expectedGerman);

  const frenchHeader = await request(runtime, "GET", "/v1/mock/tests/locale", {
    headers: { "x-appwrite-locale": "fr" },
  });
  assert.equal(text(frenchHeader.bytes), expectedFrench);

  const germanQuery = await request(runtime, "GET", "/v1/mock/tests/locale?locale=de", {
    headers: { "x-appwrite-locale": "fr" },
  });
  assert.equal(text(germanQuery.bytes), expectedGerman, "the query wins over the header");

  for (const query of ["locale=cs", "locale=non-existing", "locale="]) {
    const fallback = await request(runtime, "GET", "/v1/mock/tests/locale?" + query);
    assert.equal(fallback.status, 200);
    assert.equal(text(fallback.bytes), expectedEnglish, query);
  }
  const unknownHeader = await request(runtime, "GET", "/v1/mock/tests/locale", {
    headers: { "x-appwrite-locale": "non-existing" },
  });
  assert.equal(text(unknownHeader.bytes), expectedEnglish);
  passed("locale_translation_and_fallback");

  // --- Malformed avatar fixtures ------------------------------------------

  const badIconResponse = await request(runtime, "GET", "/v1/mock/tests/avatars/bad-icon.png");
  assert.equal(badIconResponse.status, 200);
  assert.equal(badIconResponse.header("content-type"), "text/html");
  assert.equal(text(badIconResponse.bytes), badIcon);
  passed("avatar_bad_icon_bytes");

  const truncated = await request(runtime, "GET", "/v1/mock/tests/avatars/truncated-icon.png");
  assert.equal(truncated.status, 200);
  assert.equal(truncated.header("content-type"), "image/png");
  assert.equal(Buffer.from(truncated.bytes).toString("hex"), truncatedIcon);
  passed("avatar_truncated_icon_bytes");

  const page = await request(runtime, "GET", "/v1/mock/tests/avatars/favicon-page");
  assert.equal(page.status, 200);
  assert.equal(page.header("content-type"), "text/html");
  assert.equal(text(page.bytes), faviconPage);
  passed("avatar_favicon_page");

  const pageTruncated = await request(runtime, "GET", "/v1/mock/tests/avatars/favicon-page-truncated");
  assert.equal(pageTruncated.status, 200);
  assert.equal(pageTruncated.header("content-type"), "text/html");
  assert.equal(text(pageTruncated.bytes), faviconPageTruncated);
  passed("avatar_favicon_page_truncated");

  const unknownMock = await request(runtime, "GET", "/v1/mock/tests/unknown");
  assert.equal(unknownMock.status, 404);
  assert.equal(bodyJson(unknownMock).type, "general_route_not_found");
  passed("unknown_mock_route");

  process.stdout.write(
    JSON.stringify({ suite: "mock-routes-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}