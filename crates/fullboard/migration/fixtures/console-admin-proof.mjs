// Usage: node crates/fullboard/migration/fixtures/console-admin-proof.mjs <worker bundle> <local D1 persistence directory>
//
// Exercises the console/admin surface over the real worker bundle:
//   - console signup and email/password login, with the console session cookie
//   - the console support routes in admin mode (variables, resources, scope
//     catalogues, email templates, versions) and their key paths
//   - the console project switches that gate them (console service, REST)
//   - the organization grant matrix: owner/developer/project roles grant a
//     project, admin/member do not, `$permissions` can name either, and an
//     unconfirmed or foreign membership never does
//   - cross-project denial for a console grant, a project key and an
//     organization header
//   - admin-mode reads and writes (project model, preferences, databases)
//   - admin-mode user sessions (create, list, bulk delete) and the identities list
//   - service-disabled and REST-disabled 403s for guests, with standard keys
//     and the privileged admin path let through (reference isKey/isPrivileged)
//   - the organization/projects helpers the Console calls (list, create,
//     update, get, keys, transfers)
//   - the alert unsubscribe page and one-click/JSON/DELETE mutations
//   - forged, expired, foreign-key and missing unsubscribe tokens
//   - a console redirect and the loop guard on the console host
//   - the Cloud-only Console families answering the reference guard, never 500
//
// Set FULLBOARD_MIGRATIONS to a migration directory to use a prepared copy
// instead of crates/fullboard/worker/migrations.
import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node console-admin-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS
  ? resolve(process.env.FULLBOARD_MIGRATIONS)
  : resolve(here, "../../worker/migrations");
const secret = "synthetic-console-admin-key";
const consoleUrl = "http://console.contract.example.com";
const apiHost = "api.contract.example.com";
const stamp = "2026-01-01T00:00:00.000+00:00";
const password = "Synthetic-pass-1234";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "console-admin-proof:" + scenario, status: "passed" });

// Each run owns its D1 file so a previous failed run cannot leak users or opt-outs.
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
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: secret,
      _APP_CONSOLE_URL: consoleUrl,
      _APP_CONSOLE_WHITELIST_ROOT: "disabled",
      _APP_DOMAIN: apiHost,
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

// Miniflare's D1 exec() only takes a single line per query, so migrations are
// split into complete statements, keeping trigger bodies and quoted text intact.
function clean(sql) {
  let output = "";
  let quote = null;
  let lineComment = false;
  let blockComment = false;
  for (let i = 0; i < sql.length; i += 1) {
    const character = sql[i];
    if (lineComment) {
      if (character === "\n") { lineComment = false; output += character; } else output += " ";
      continue;
    }
    if (blockComment) {
      if (character === "*" && sql[i + 1] === "/") { blockComment = false; output += "  "; i += 1; }
      else output += character === "\n" ? character : " ";
      continue;
    }
    if (quote) {
      output += character;
      if (character === quote) {
        if (sql[i + 1] === quote) { output += sql[i + 1]; i += 1; }
        else quote = null;
      }
      continue;
    }
    if (character === "-" && sql[i + 1] === "-") { lineComment = true; output += "  "; i += 1; continue; }
    if (character === "/" && sql[i + 1] === "*") { blockComment = true; output += "  "; i += 1; continue; }
    if (character === "'" || character === '"' || character === "`") quote = character;
    output += character;
  }
  return output;
}

function split(raw) {
  const sql = clean(raw);
  const statements = [];
  let start = 0;
  let quote = null;
  let word = "";
  let trigger = false;
  let depth = 0;
  const flushWord = () => {
    if (!word) return;
    const upper = word.toUpperCase();
    if (!trigger && upper === "TRIGGER") trigger = true;
    if (trigger) {
      if (upper === "BEGIN" || upper === "CASE") depth += 1;
      else if (upper === "END") depth -= 1;
    }
    word = "";
  };
  for (let i = 0; i < sql.length; i += 1) {
    const character = sql[i];
    if (quote) {
      if (character === quote) {
        if (sql[i + 1] === quote) i += 1;
        else quote = null;
      }
      continue;
    }
    if (character === "'" || character === '"' || character === "`") { flushWord(); quote = character; continue; }
    if (/[A-Za-z_]/.test(character)) { word += character; continue; }
    flushWord();
    if (character === ";") {
      if (trigger && depth > 0) continue;
      const statement = sql.slice(start, i + 1).trim();
      if (statement) statements.push(statement);
      start = i + 1;
      trigger = false;
      depth = 0;
    }
  }
  const tail = sql.slice(start).trim();
  if (tail) statements.push(tail);
  return statements;
}

const b64url = (value) => Buffer.from(typeof value === "string" ? value : JSON.stringify(value)).toString("base64url");
const token = (claims, key, ttl = 60 * 60 * 24 * 90) => {
  const now = Math.floor(Date.now() / 1000);
  const message = b64url({ typ: "JWT", alg: "HS256" }) + "." + b64url({ ...claims, iat: now, exp: now + ttl });
  return message + "." + createHmac("sha256", key).update(message).digest("base64url");
};
const digest = (value) => createHash("sha256").update(value).digest("hex");

try {
  const db = await runtime.getD1Database("PLATFORM");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    for (const statement of split(readFileSync(resolve(migrations, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();

  async function request(host, path, { method = "GET", project = "console", headers = {}, body } = {}) {
    const merged = { "x-appwrite-project": project, ...headers };
    if (body !== undefined) {
      merged["content-type"] = "application/json";
    }
    return runtime.dispatchFetch(`http://${host}${path}`, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
  }

  async function json(response) {
    const text = await response.text();
    try {
      return JSON.parse(text);
    } catch {
      return text;
    }
  }

  async function expectStatus(response, status, label) {
    const payload = await json(response);
    assert.equal(response.status, status, `${label}: ${JSON.stringify(payload)}`);
    return payload;
  }

  // The reference answers 401 without a confirmed membership and 404
  // (project_not_found) once one exists but lacks the project's read
  // permission. The shared grant predicate collapses both into a denial;
  // either code is accepted, but the project body must never be returned.
  async function expectDenied(response, label) {
    const payload = await json(response);
    assert.ok([401, 404].includes(response.status), `${label}: expected a denial, got ${response.status} ${JSON.stringify(payload)}`);
    assert.ok(
      ["user_unauthorized", "project_not_found", "general_unauthorized_scope"].includes(payload.type),
      `${label}: unexpected error type ${JSON.stringify(payload)}`,
    );
    assert.equal(payload.$id, undefined, `${label} leaked the project body`);
    assert.equal(payload.name, undefined, `${label} leaked the project name`);
    return payload;
  }

  // 1. Console accounts and their sessions. Every account is a console user;
  // the organization memberships seeded below decide the grant matrix.
  const accounts = {
    owner: ["grant-owner", "grant-owner@example.com", "Grant Owner"],
    admin: ["grant-admin", "grant-admin@example.com", "Grant Admin"],
    developer: ["grant-developer", "grant-developer@example.com", "Grant Developer"],
    member: ["grant-member", "grant-member@example.com", "Grant Member"],
    unconfirmed: ["grant-unconfirmed", "grant-unconfirmed@example.com", "Grant Unconfirmed"],
    projectOwner: ["grant-project-owner", "grant-project-owner@example.com", "Grant Project Owner"],
    projectDeveloper: ["grant-project-developer", "grant-project-developer@example.com", "Grant Project Developer"],
    siblingRole: ["grant-sibling-role", "grant-sibling-role@example.com", "Grant Sibling Role"],
    otherTeam: ["grant-other-team", "grant-other-team@example.com", "Grant Other Team"],
    blocked: ["grant-blocked", "grant-blocked@example.com", "Grant Blocked"],
    outsider: ["grant-outsider", "grant-outsider@example.com", "Grant Outsider"],
  };
  const cookies = {};
  for (const [name, [userId, email, display]] of Object.entries(accounts)) {
    const signup = await request(apiHost, "/v1/account", {
      method: "POST",
      body: { userId, email, password, name: display },
    });
    if (signup.status !== 201) {
      assert.equal(signup.status, 201, `${name}: ${JSON.stringify(await json(signup))}`);
    }
    const login = await request(apiHost, "/v1/account/sessions/email", {
      method: "POST",
      body: { email, password },
    });
    const loginBody = await json(login);
    assert.equal(login.status, 201, `${name}: ${JSON.stringify(loginBody)}`);
    assert.equal(loginBody.userId, userId);
    const setCookie = login.headers.get("set-cookie") ?? "";
    const cookie = setCookie.match(/a_session_console=[^;]+/)?.[0];
    assert.ok(cookie, `${name}: login did not set the a_session_console cookie: ${setCookie}`);
    cookies[name] = cookie;
  }
  passed("console_signup_login_session");

  // 2. The organization, its members and its projects. A project without
  // `$permissions` uses the create defaults (owner/developer read); one with
  // `$permissions` names exactly the roles that may read it.
  const membership = (id, user, roles, confirmed = 1) =>
    stmt(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console',?,?,?,?,?,?,?,?,?)",
      id,
      "matrix-team",
      user,
      JSON.stringify(roles),
      confirmed,
      stamp,
      stamp,
      stamp,
      stamp,
    );
  const otherMembership = stmt(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console',?,?,?,?,1,?,?,?,?)",
    "membership-other-team",
    "other-team",
    accounts.otherTeam[0],
    JSON.stringify(["owner"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );
  const project = (id, name, team, metadata = {}, switches = {}) =>
    stmt(
      "INSERT INTO platform_projects(id,display_name,project_metadata,services,rest_enabled,graphql_enabled,account_enabled,locale_enabled) VALUES(?,?,?,?,?,1,1,1)",
      id,
      name,
      JSON.stringify({
        ...(team === null ? {} : { teamId: team, teamInternalId: team === "matrix-team" ? "1" : "2" }),
        $createdAt: stamp,
        $updatedAt: stamp,
        ...metadata,
      }),
      JSON.stringify(switches.services ?? {}),
      switches.rest ?? 1,
    );
  const key = (projectId, id, value, scopes) =>
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,NULL,?,'{}',0)",
      projectId,
      digest(value),
      JSON.stringify(scopes),
      id,
    );

  const secrets = {
    matrix: "standard_matrix_proof_key",
    other: "standard_other_proof_key",
    disabled: "standard_disabled_proof_key",
    restoff: "standard_restoff_proof_key",
    consoleRead: "standard_console_read_key",
    consoleNarrow: "standard_console_narrow_key",
  };
  await db.batch([
    stmt("INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES('console',?,?,?,?,1)", "matrix-team", "Matrix Team", stamp, stamp),
    stmt("INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES('console',?,?,?,?,2)", "other-team", "Other Team", stamp, stamp),
    membership("membership-owner", accounts.owner[0], ["owner"]),
    membership("membership-admin", accounts.admin[0], ["admin"]),
    membership("membership-developer", accounts.developer[0], ["developer"]),
    membership("membership-member", accounts.member[0], ["member"]),
    membership("membership-unconfirmed", accounts.unconfirmed[0], ["owner"], 0),
    membership("membership-project-owner", accounts.projectOwner[0], ["project-matrix-project-owner"]),
    membership("membership-project-developer", accounts.projectDeveloper[0], ["project-matrix-project-developer"]),
    membership("membership-sibling-role", accounts.siblingRole[0], ["project-sibling-project-owner"]),
    membership("membership-blocked", accounts.blocked[0], ["owner"]),
    otherMembership,
    project("matrix-project", "Matrix Project", "matrix-team"),
    project("sibling-project", "Sibling Project", "matrix-team"),
    project("other-project", "Other Project", "other-team"),
    project("bare-project", "Bare Project", null),
    project("permissions-project", "Permissions Project", "matrix-team", {
      $permissions: ['read("team:matrix-team/admin")', 'read("team:matrix-team/member")'],
    }),
    project("disabled-project", "Disabled Project", "matrix-team", {}, {
      services: { databases: false, tablesdb: false, storage: false },
    }),
    project("rest-off-project", "REST Off Project", "matrix-team", {}, { rest: 0 }),
    key("matrix-project", "key-matrix", secrets.matrix, ["projects.read", "project.read", "project.write"]),
    key("other-project", "key-other", secrets.other, ["projects.read", "project.read", "project.write"]),
    key("disabled-project", "key-disabled", secrets.disabled, ["tables.read", "tables.write", "collections.read", "collections.write", "rows.read", "rows.write"]),
    key("rest-off-project", "key-restoff", secrets.restoff, ["tables.read", "tables.write", "collections.read", "collections.write", "rows.read", "rows.write"]),
    key("console", "key-console-read", secrets.consoleRead, ["projects.read"]),
    key("console", "key-console-narrow", secrets.consoleNarrow, ["files.read"]),
    stmt("UPDATE platform_users SET enabled=0 WHERE (project_id,id)=('console',?)", accounts.blocked[0]),
  ]);

  const admin = (cookie) => ({ cookie, "x-appwrite-mode": "admin" });

  async function adminRequest(path, { cookie, project = "matrix-project", method = "GET", body } = {}) {
    return request(apiHost, path, {
      method,
      project,
      headers: admin(cookie),
      body,
    });
  }

  async function organizationRequest(path, { cookie, team = "matrix-team", method = "GET", body } = {}) {
    return request(apiHost, path, {
      method,
      headers: { cookie, "x-appwrite-organization": team },
      body,
    });
  }

  // 3. The console support routes keep working in admin mode. `mode=admin` on
  // the console project is the ordinary console request, not a managed project.
  const adminVariables = await request(apiHost, "/v1/console/variables?mode=admin", {
    headers: { cookie: cookies.owner },
  });
  const variables = await expectStatus(adminVariables, 200, "console variables in admin mode");
  assert.equal(variables._APP_DB_ADAPTER, "d1");
  assert.equal(typeof variables.supportForSchemas, "boolean");
  const guestVariables = await request(apiHost, "/v1/console/variables?mode=admin");
  assert.equal(guestVariables.status, 401, "a guest must not read console variables");
  assert.equal((await json(guestVariables)).type, "general_unauthorized_scope");
  const scopesAdmin = await request(apiHost, "/v1/console/scopes/project?mode=admin");
  const scopeCatalogue = await expectStatus(scopesAdmin, 200, "project scopes in admin mode");
  assert.ok(scopeCatalogue.total > 0);
  assert.ok(scopeCatalogue.scopes.some((scope) => scope.$id === "project.read"));
  const scopesUncounted = await request(apiHost, "/v1/console/scopes/organization?mode=admin&total=false");
  const organizationScopes = await expectStatus(scopesUncounted, 200, "organization scopes without a total");
  assert.equal(organizationScopes.total, 0);
  assert.ok(organizationScopes.scopes.some((scope) => scope.$id === "projects.read"));
  const providers = await expectStatus(
    await request(apiHost, "/v1/console/oauth2-providers?mode=admin"),
    200,
    "oauth2 providers in admin mode",
  );
  assert.ok(Array.isArray(providers.oAuth2Providers));
  const templateAdmin = await expectStatus(
    await request(apiHost, "/v1/console/templates/email/recovery?mode=admin&locale=en"),
    200,
    "email template in admin mode",
  );
  assert.equal(templateAdmin.templateId, "recovery");
  const versions = await expectStatus(await request(apiHost, "/versions"), 200, "versions");
  assert.equal(typeof versions.server, "string");
  const foreignVariables = await request(apiHost, "/v1/console/variables", { project: "matrix-project" });
  assert.equal(foreignVariables.status, 401);
  assert.equal((await json(foreignVariables)).type, "general_access_forbidden");
  passed("console_routes_admin_mode");

  // 4. Resource availability: a console route that validates custom domains.
  const available = await request(apiHost, "/v1/console/resources?type=rules&value=proof.example.com", {
    headers: { cookie: cookies.owner },
  });
  assert.equal(available.status, 204, await available.text());
  const scoped = await request(apiHost, "/v1/console/resources?mode=admin&type=rules&value=scoped.example.com", {
    headers: { cookie: cookies.owner },
  });
  assert.equal(scoped.status, 204, await scoped.text());
  const badType = await request(apiHost, "/v1/console/resources?type=domains&value=proof.example.com", {
    headers: { cookie: cookies.owner },
  });
  assert.equal(badType.status, 400);
  assert.equal((await json(badType)).type, "general_argument_invalid");
  const badValue = await request(apiHost, "/v1/console/resources?type=rules&value=https%3A%2F%2Fproof.example.com", {
    headers: { cookie: cookies.owner },
  });
  assert.equal(badValue.status, 400);
  await db.batch([
    stmt(
      "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document) VALUES('matrix-project','rule-taken','taken.example.com',0,?)",
      JSON.stringify({ $id: "rule-taken", domain: "taken.example.com", status: "created", type: "api" }),
    ),
  ]);
  const taken = await request(apiHost, "/v1/console/resources?type=rules&value=taken.example.com", {
    headers: { cookie: cookies.owner },
  });
  assert.equal(taken.status, 409);
  assert.equal((await json(taken)).type, "resource_already_exists");
  passed("console_resource_availability");

  // 5. Console keys: only a console key holding `projects.read` reaches the
  // server-side path, and a key from another project never does.
  const consoleKey = await request(apiHost, "/v1/console/variables", {
    headers: { "x-appwrite-key": secrets.consoleRead },
  });
  const consoleKeyBody = await expectStatus(consoleKey, 200, "console variables with a console key");
  assert.equal(consoleKeyBody._APP_DB_ADAPTER, "d1");
  const narrowKey = await request(apiHost, "/v1/console/variables", {
    headers: { "x-appwrite-key": secrets.consoleNarrow },
  });
  assert.equal(narrowKey.status, 401);
  const narrowBody = await json(narrowKey);
  assert.equal(narrowBody.type, "general_unauthorized_scope");
  assert.match(narrowBody.message, /projects\.read/);
  const foreignKey = await request(apiHost, "/v1/console/variables", {
    headers: { "x-appwrite-key": secrets.matrix },
  });
  assert.equal(foreignKey.status, 401);
  assert.equal((await json(foreignKey)).type, "user_unauthorized");
  passed("console_variables_key_access");

  // 6. Grant matrix: the organization membership decides admin access. An
  // owner, developer or the project's own project-role may read the project;
  // an organization admin or a plain member may not, unless `$permissions`
  // names them. A confirmed membership is required, and a role for a sibling
  // project does not carry over.
  const grants = [
    ["owner", cookies.owner, "matrix-project", true],
    ["developer", cookies.developer, "matrix-project", true],
    ["project-owner", cookies.projectOwner, "matrix-project", true],
    ["project-developer", cookies.projectDeveloper, "matrix-project", true],
    ["admin", cookies.admin, "matrix-project", false],
    ["member", cookies.member, "matrix-project", false],
    ["unconfirmed", cookies.unconfirmed, "matrix-project", false],
    ["sibling-role", cookies.siblingRole, "matrix-project", false],
    ["other-team", cookies.otherTeam, "matrix-project", false],
    ["outsider", cookies.outsider, "matrix-project", false],
    ["permissions-owner", cookies.owner, "permissions-project", false],
    ["permissions-admin", cookies.admin, "permissions-project", true],
    ["permissions-member", cookies.member, "permissions-project", true],
    ["permissions-project-owner", cookies.projectOwner, "permissions-project", false],
    ["sibling-read", cookies.owner, "sibling-project", true],
    ["bare-project", cookies.owner, "bare-project", false],
    ["blocked-owner", cookies.blocked, "matrix-project", false],
  ];
  for (const [name, cookie, projectId, allowed] of grants) {
    const response = await organizationRequest(`/v1/organization/projects/${projectId}`, { cookie });
    if (allowed) {
      const body = await expectStatus(response, 200, `grant ${name} on ${projectId}`);
      assert.equal(body.$id, projectId);
    } else {
      const body = await json(response);
      if (name === "blocked-owner") {
        assert.equal(response.status, 403, `grant ${name}: ${JSON.stringify(body)}`);
        assert.equal(body.type, "user_blocked");
      } else {
        assert.ok([401, 404].includes(response.status), `grant ${name} on ${projectId}: expected a denial, got ${response.status}`);
        assert.ok(
          ["user_unauthorized", "project_not_found", "general_unauthorized_scope"].includes(body.type),
          `grant ${name}: unexpected error type ${JSON.stringify(body)}`,
        );
        assert.equal(body.$id, undefined, `grant ${name} leaked the project body`);
        assert.equal(body.name, undefined, `grant ${name} leaked the project name`);
      }
    }
  }
  // The organization header is required and must name the project's team.
  const noHeader = await request(apiHost, "/v1/organization/projects/matrix-project", { headers: { cookie: cookies.owner } });
  assert.equal(noHeader.status, 404);
  assert.equal((await json(noHeader)).type, "team_not_found");
  const wrongHeader = await request(apiHost, "/v1/organization/projects/matrix-project", {
    headers: { cookie: cookies.owner, "x-appwrite-organization": "other-team" },
  });
  assert.equal(wrongHeader.status, 401);
  assert.equal((await json(wrongHeader)).type, "user_unauthorized");
  const missingSession = await request(apiHost, "/v1/organization/projects/matrix-project", {
    headers: { "x-appwrite-organization": "matrix-team" },
  });
  assert.equal(missingSession.status, 401);
  passed("grant_matrix_console_membership");

  // 7. Cross-project isolation: a grant, key or header for one project must
  // never authorize another, and a console route keeps its console tenant.
  const crossRead = await adminRequest("/v1/project", { cookie: cookies.owner, project: "other-project" });
  await expectDenied(crossRead, "matrix owner reading other-project");
  const crossWrite = await adminRequest("/v1/project/prefs", {
    cookie: cookies.owner,
    project: "other-project",
    method: "PUT",
    body: { prefs: { proof: "cross-project" } },
  });
  await expectDenied(crossWrite, "matrix owner writing other-project");
  const crossKey = await request(apiHost, "/v1/project", {
    project: "other-project",
    headers: { "x-appwrite-key": secrets.matrix },
  });
  assert.equal(crossKey.status, 401);
  assert.equal((await json(crossKey)).type, "user_unauthorized");
  const siblingRead = await adminRequest("/v1/project", { cookie: cookies.siblingRole, project: "sibling-project" });
  const siblingBody = await expectStatus(siblingRead, 200, "sibling role on its own project");
  assert.equal(siblingBody.$id, "sibling-project");
  const siblingOnMatrix = await adminRequest("/v1/project", { cookie: cookies.siblingRole, project: "matrix-project" });
  await expectDenied(siblingOnMatrix, "sibling-project role on matrix-project");
  const matrixOnConsole = await request(apiHost, "/v1/console/variables", {
    headers: { cookie: cookies.owner, "x-appwrite-project": "matrix-project" },
  });
  assert.equal(matrixOnConsole.status, 401);
  assert.equal((await json(matrixOnConsole)).type, "general_access_forbidden");
  const consoleKeyOnMatrix = await request(apiHost, "/v1/project", {
    project: "matrix-project",
    headers: { "x-appwrite-key": secrets.consoleRead },
  });
  assert.equal(consoleKeyOnMatrix.status, 401);
  assert.equal((await json(consoleKeyOnMatrix)).type, "user_unauthorized");
  passed("tenant_isolation_cross_project");

  // 8. Admin-mode reads and writes through a project namespace.
  const projectRead = await adminRequest("/v1/project", { cookie: cookies.owner });
  const projectBody = await expectStatus(projectRead, 200, "matrix owner reading the project");
  assert.equal(projectBody.$id, "matrix-project");
  assert.equal(projectBody.teamId, "matrix-team");
  const prefsWrite = await adminRequest("/v1/project/prefs", {
    cookie: cookies.owner,
    method: "PUT",
    body: { prefs: { proof: "admin-mode" } },
  });
  assert.deepEqual(await expectStatus(prefsWrite, 200, "matrix owner writing prefs"), { proof: "admin-mode" });
  const prefsRead = await adminRequest("/v1/project/prefs", { cookie: cookies.owner });
  assert.deepEqual(await expectStatus(prefsRead, 200, "matrix owner reading prefs"), { proof: "admin-mode" });
  const memberPrefs = await adminRequest("/v1/project/prefs", {
    cookie: cookies.member,
    method: "PUT",
    body: { prefs: { proof: "member" } },
  });
  await expectDenied(memberPrefs, "member writing prefs");
  assert.deepEqual(
    await json(await adminRequest("/v1/project/prefs", { cookie: cookies.owner })),
    { proof: "admin-mode" },
    "a denied write must not change the stored preferences",
  );
  const databaseCreate = await adminRequest("/v1/databases", {
    cookie: cookies.owner,
    method: "POST",
    body: { databaseId: "matrix-db", name: "Matrix DB" },
  });
  const database = await expectStatus(databaseCreate, 201, "matrix owner creating a database");
  assert.equal(database.$id, "matrix-db");
  const databaseList = await adminRequest("/v1/databases", { cookie: cookies.owner });
  const databases = await expectStatus(databaseList, 200, "matrix owner listing databases");
  assert.ok(databases.databases.some((entry) => entry.$id === "matrix-db"));
  const memberDatabase = await adminRequest("/v1/databases", {
    cookie: cookies.member,
    method: "POST",
    body: { databaseId: "member-db", name: "Member DB" },
  });
  await expectDenied(memberDatabase, "member creating a database");
  const projectKeyRead = await request(apiHost, "/v1/project", {
    project: "matrix-project",
    headers: { "x-appwrite-key": secrets.matrix },
  });
  assert.equal((await expectStatus(projectKeyRead, 200, "project key reading the project")).$id, "matrix-project");
  passed("admin_mode_project_reads");
  passed("admin_mode_project_writes");

  // The admin Users routes the Console's user page calls (`auth: [ADMIN, KEY]` in
  // Users/Sessions/XList.php, Create.php, Bulk/Delete.php and Identities/XList.php):
  // a user's sessions and the identities list accept the console grant in admin
  // mode, and a member without the project grant is still denied.
  const adminUser = await adminRequest("/v1/users", {
    cookie: cookies.owner,
    method: "POST",
    body: { userId: "matrix-user", email: "matrix-user@example.com", password: "matrix-user-pass" },
  });
  await expectStatus(adminUser, 201, "matrix owner creating a user");
  const adminSession = await adminRequest("/v1/users/matrix-user/sessions", { cookie: cookies.owner, method: "POST" });
  assert.equal((await expectStatus(adminSession, 201, "matrix owner creating a user session")).userId, "matrix-user");
  const adminSessions = await adminRequest("/v1/users/matrix-user/sessions", { cookie: cookies.owner });
  assert.equal((await expectStatus(adminSessions, 200, "matrix owner listing a user's sessions")).total, 1);
  await expectDenied(
    await adminRequest("/v1/users/matrix-user/sessions", { cookie: cookies.member }),
    "member listing a user's sessions",
  );
  await expectDenied(
    await adminRequest("/v1/users/matrix-user/sessions", { cookie: cookies.outsider }),
    "outsider listing a user's sessions",
  );
  const adminIdentities = await adminRequest("/v1/users/identities", { cookie: cookies.owner });
  const identities = await expectStatus(adminIdentities, 200, "matrix owner listing identities");
  assert.equal(identities.total, 0);
  assert.deepEqual(identities.identities, []);
  await expectDenied(await adminRequest("/v1/users/identities", { cookie: cookies.member }), "member listing identities");
  const adminSessionsDelete = await adminRequest("/v1/users/matrix-user/sessions", {
    cookie: cookies.owner,
    method: "DELETE",
  });
  assert.equal(adminSessionsDelete.status, 204, await adminSessionsDelete.text());
  const afterDelete = await adminRequest("/v1/users/matrix-user/sessions", { cookie: cookies.owner });
  assert.equal((await expectStatus(afterDelete, 200, "sessions after the bulk delete")).total, 0);
  passed("admin_mode_user_sessions_and_identities");

  // 9. Service and protocol switches. Guests get the reference 403; a standard
  // key and a privileged admin grant still reach the service, since both gates
  // exempt `isPrivileged || isKey` (app/controllers/shared/api.php:538-555).
  for (const [name, projectId, scope] of [
    ["service", "disabled-project", "databases"],
    ["rest", "rest-off-project", "databases"],
  ]) {
    const guest = await request(apiHost, "/v1/databases", { project: projectId });
    const guestBody = await expectStatus(guest, 403, `guest ${name} gate`);
    assert.equal(guestBody.type, name === "service" ? "general_service_disabled" : "general_api_disabled");
    const keyed = await request(apiHost, "/v1/databases", {
      project: projectId,
      headers: { "x-appwrite-key": name === "service" ? secrets.disabled : secrets.restoff },
    });
    // The key holds no `databases.read`: past the switch, its own scopes answer
    // (step 9, app/controllers/shared/api.php:557-561), not the switch.
    const keyedBody = await expectStatus(keyed, 401, `key passes the ${name} gate`);
    assert.equal(keyedBody.type, "general_unauthorized_scope");
    const privileged = await adminRequest("/v1/databases", { cookie: cookies.owner, project: projectId });
    assert.equal(privileged.status, 200, `admin must reach a project with the ${name} switch off`);
    assert.equal((await json(privileged)).total, 0);
    const outsider = await adminRequest("/v1/databases", { cookie: cookies.outsider, project: projectId });
    await expectDenied(outsider, `outsider on ${name}-gated project`);
  }
  const tablesGuest = await request(apiHost, "/v1/tablesdb", { project: "disabled-project" });
  assert.equal(tablesGuest.status, 403);
  assert.equal((await json(tablesGuest)).type, "general_service_disabled");
  passed("service_and_rest_gates");

  // 10. The organization/projects helpers the Console calls.
  const projectList = await organizationRequest("/v1/organization/projects", { cookie: cookies.owner });
  const projects = await expectStatus(projectList, 200, "organization project list");
  assert.ok(projects.total >= 3);
  const listed = projects.projects.map((entry) => entry.$id);
  assert.ok(listed.includes("matrix-project"));
  assert.ok(listed.includes("sibling-project"));
  assert.ok(!listed.includes("other-project"), "another team's project leaked into the list");
  const created = await organizationRequest("/v1/organization/projects", {
    cookie: cookies.owner,
    method: "POST",
    body: { projectId: "proof-project", name: "Proof Project" },
  });
  const createdBody = await expectStatus(created, 201, "organization project create");
  assert.equal(createdBody.$id, "proof-project");
  assert.equal(createdBody.teamId, "matrix-team");
  const stored = await get("SELECT project_metadata AS metadata FROM platform_projects WHERE id='proof-project'");
  assert.ok(
    JSON.parse(stored.metadata).$permissions.includes('read("team:matrix-team/owner")'),
    "the created project must carry its organization's read permissions",
  );
  const updated = await organizationRequest("/v1/organization/projects/proof-project", {
    cookie: cookies.owner,
    method: "PATCH",
    body: { name: "Proof Project Updated" },
  });
  assert.equal((await expectStatus(updated, 200, "organization project update")).name, "Proof Project Updated");
  const fetched = await organizationRequest("/v1/organization/projects/proof-project", { cookie: cookies.developer });
  assert.equal((await expectStatus(fetched, 200, "organization project get")).name, "Proof Project Updated");
  const foreignTeam = await organizationRequest("/v1/organization/projects/proof-project", {
    cookie: cookies.otherTeam,
    team: "other-team",
  });
  assert.equal(foreignTeam.status, 404);
  assert.equal((await json(foreignTeam)).type, "project_not_found");
  const projectKeys = await organizationRequest("/v1/organization/projects/matrix-project/keys", { cookie: cookies.owner });
  const keyList = await expectStatus(projectKeys, 200, "organization project keys");
  assert.ok(Array.isArray(keyList.keys));
  const memberKeys = await organizationRequest("/v1/organization/projects/matrix-project/keys", { cookie: cookies.member });
  assert.equal(memberKeys.status, 401);
  const transfers = await organizationRequest("/v1/organization/transfers", { cookie: cookies.owner });
  const transferList = await expectStatus(transfers, 200, "organization transfers");
  assert.ok(Array.isArray(transferList.transfers));
  passed("organization_project_helpers");

  // 11. The alert unsubscribe page and mutations, with a token bound to the
  // signed-in user and a monitor that belongs to the matrix project.
  const hasMonitors = (await get("SELECT count(*) AS present FROM sqlite_master WHERE type='table' AND name='platform_monitors'")).present > 0;
  if (hasMonitors) {
    await stmt(
      "INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,metric,comparator,threshold,window_seconds,cooldown_seconds,rules,created_at,updated_at) VALUES('matrix-project',?,?,'usage','project','','network.requests','greaterThan',0,3600,3600,'[]',?,?)",
      "monitor-proof",
      "Proof Monitor",
      stamp,
      stamp,
    ).run();
  }
  const claims = { userId: accounts.owner[0], monitorId: "monitor-proof", type: "usage", purpose: "alerts_unsubscribe" };
  const valid = token(claims, secret);
  const page = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`);
  const pageBody = await expectStatus(page, 200, "unsubscribe page");
  assert.equal(pageBody.monitorName, hasMonitors ? "Proof Monitor" : "");
  assert.equal(pageBody.projectName, hasMonitors ? "Matrix Project" : "");
  assert.equal(pageBody.type, "usage");
  assert.equal(pageBody.optOut, true);
  assert.equal(pageBody.monitor, false);
  assert.equal(pageBody.all, false);
  assert.deepEqual(Object.keys(pageBody).sort(), ["all", "monitor", "monitorName", "optOut", "projectName", "type"]);
  const pageAdmin = await request(
    apiHost,
    `/v1/console/alerts/unsubscribe?project=console&mode=admin&token=${encodeURIComponent(valid)}`,
  );
  assert.equal(pageAdmin.status, 200, "the unsubscribe page must survive admin mode");

  // RFC 8058 one-click carries the token in the query of a form post.
  const oneClick = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: undefined,
  });
  assert.equal(oneClick.status, 204, await oneClick.text());
  assert.equal(await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console',?)", accounts.owner[0]).then((row) => row.value), '["monitor-proof"]');

  const jsonPost = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid } });
  assert.equal(jsonPost.status, 204, await jsonPost.text());
  assert.equal((await json(await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`))).monitor, true);

  const allPost = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid, scope: "all" } });
  assert.equal(allPost.status, 204, await allPost.text());
  const allPage = await json(await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`));
  assert.equal(allPage.all, true);
  assert.equal(allPage.monitor, true);
  assert.deepEqual(
    JSON.parse(await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console',?)", accounts.owner[0]).then((row) => row.value)),
    ["monitor-proof", "type:usage"],
  );

  const allDelete = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "DELETE", body: { token: valid, scope: "all" } });
  assert.equal(allDelete.status, 204, await allDelete.text());
  const monitorDelete = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "DELETE", body: { token: valid } });
  assert.equal(monitorDelete.status, 204, await monitorDelete.text());
  assert.deepEqual(
    JSON.parse(await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console',?)", accounts.owner[0]).then((row) => row.value)),
    [],
  );
  if (hasMonitors) {
    await stmt("DELETE FROM platform_monitors WHERE (project_id,id)=('matrix-project','monitor-proof')").run();
  }
  const deletedPage = await json(await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`));
  assert.equal(deletedPage.monitorName, "");
  assert.equal(deletedPage.projectName, "");
  assert.equal(deletedPage.type, "usage");
  passed("alert_unsubscribe_valid_links");

  // 12. Forged, expired, foreign-key, missing tokens and invalid scopes change nothing.
  const forged = (() => {
    const [head, , signature] = valid.split(".");
    return head + "." + b64url({ ...claims, iat: Math.floor(Date.now() / 1000), exp: Math.floor(Date.now() / 1000) + 3600, monitorId: "monitor-other" }) + "." + signature;
  })();
  const expired = token(claims, secret, -60);
  const foreign = token(claims, "another-secret");
  for (const [name, invalid] of [["tampered", forged], ["expired", expired], ["foreign", foreign], ["missing", ""]]) {
    const response = await request(
      apiHost,
      `/v1/console/alerts/unsubscribe?project=console${invalid ? "&token=" + encodeURIComponent(invalid) : ""}`,
    );
    assert.equal(response.status, 401, name);
    assert.equal((await json(response)).type, "user_invalid_token", name);
  }
  const badScope = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid, scope: "everything" } });
  assert.equal(badScope.status, 400);
  assert.equal((await json(badScope)).type, "general_argument_invalid");
  passed("alert_unsubscribe_invalid_links");

  // 13. Redirects re-encode the query, carry the console web headers, and never loop.
  const redirect = await request(apiHost, "/login?redirect=%2Fconsole&space=a+b", { project: "" });
  assert.equal(redirect.status, 302);
  assert.equal(redirect.headers.get("location"), consoleUrl + "/sign-in?redirect=%2Fconsole&space=a+b");
  assert.equal(redirect.headers.get("x-frame-options"), "SAMEORIGIN");
  assert.equal(redirect.headers.get("x-ua-compatible"), "IE=Edge");
  assert.match(redirect.headers.get("x-xss-protection"), /^1; mode=block; report=\/v1\/xss\?url=/);
  const recover = await request(apiHost, "/recover?userId=console-root&secret=proof", { project: "" });
  assert.equal(recover.status, 302);
  assert.equal(recover.headers.get("location"), consoleUrl + "/reset?userId=console-root&secret=proof");
  const root = await request(apiHost, "/", { project: "" });
  assert.equal(root.status, 302);
  assert.equal(root.headers.get("location"), consoleUrl + "/");
  const loop = await request("console.contract.example.com", "/login");
  assert.equal(loop.status, 404);
  // `/login` is not a `/v1` route: the reference 404 is its HTML error view.
  assert.ok(String(await json(loop)).includes("<span class='type'>general_route_not_found</span>"));
  passed("console_redirects");

  // 14. The default email template route serves the reference model.
  const template = await request(apiHost, "/v1/console/templates/email/recovery?locale=en");
  const templateBody = await expectStatus(template, 200, "email template");
  assert.equal(templateBody.templateId, "recovery");
  assert.equal(templateBody.locale, "en");
  assert.equal(templateBody.subject, "Password Reset for {{project}}");
  assert.match(templateBody.message, /Follow this link to reset your/);
  assert.equal(templateBody.senderEmail, "");
  const badTemplate = await request(apiHost, "/v1/console/templates/email/unknown");
  assert.equal(badTemplate.status, 400);
  assert.equal((await json(badTemplate)).type, "general_argument_invalid");
  passed("console_email_template");

  // 15. Cloud-only Console families answer a JSON guard (404/403/501), never a
  // 500 or a stack-trace body. Paths are selected from the frontend-only list
  // in docs/console-api-coverage.md plus the Console's own Cloud-only calls.
  const cloudOnly = [
    ["GET", "/v1/console/regions"],
    ["GET", "/v1/console/plans"],
    ["GET", "/v1/console/databases"],
    ["GET", "/v1/domains"],
    ["GET", "/v1/organizations"],
    ["GET", "/v1/apps"],
    ["GET", "/v1/agent"],
    ["GET", "/v1/waf/rules"],
    ["GET", "/v1/backups"],
    ["GET", "/v1/projects/matrix-project/status"],
    ["POST", "/v1/projects/matrix-project/console-access"],
  ];
  for (const [method, path] of cloudOnly) {
    const response = await request(apiHost, path, { method, headers: { cookie: cookies.owner } });
    assert.ok([400, 403, 404, 501].includes(response.status), `${method} ${path} answered ${response.status}, not a Cloud-only guard`);
    const guard = await json(response);
    assert.equal(typeof guard, "object", `${method} ${path} did not answer JSON`);
    assert.notEqual(guard.type, "general_server_error", `${method} ${path} answered a server error`);
    if (response.status === 404) assert.equal(guard.type, "general_route_not_found", `${method} ${path}`);
  }
  const smtpTest = await adminRequest("/v1/project/smtp/tests", {
    cookie: cookies.owner,
    method: "POST",
    body: {
      emails: ["recipient@example.com"],
      senderEmail: "noreply@example.com",
      senderName: "Proof",
      host: "smtp.example.com",
      port: 587,
      username: "proof",
      password: "proof",
      secure: "tls",
    },
  });
  const smtpBody = await expectStatus(smtpTest, 501, "SMTP test without a transport");
  assert.equal(smtpBody.type, "general_service_unsupported");
  passed("cloud_only_guards");

  // 16. The console project's own switches gate the support routes in both
  // modes, and the admin path does not bypass them for an ordinary session.
  try {
    await stmt("UPDATE platform_projects SET services='{\"console\":false}' WHERE id='console'").run();
    const serviceAdmin = await request(apiHost, "/v1/console/variables?mode=admin", { headers: { cookie: cookies.owner } });
    assert.equal(serviceAdmin.status, 403);
    assert.equal((await json(serviceAdmin)).type, "general_service_disabled");
    const servicePublic = await request(apiHost, "/v1/console/scopes/project?mode=admin");
    assert.equal(servicePublic.status, 403);
    assert.equal((await json(servicePublic)).type, "general_service_disabled");
  } finally {
    await stmt("UPDATE platform_projects SET services='{}' WHERE id='console'").run();
  }
  try {
    await stmt("UPDATE platform_projects SET rest_enabled=0 WHERE id='console'").run();
    const restAdmin = await request(apiHost, "/v1/console/variables?mode=admin", { headers: { cookie: cookies.owner } });
    assert.equal(restAdmin.status, 403);
    assert.equal((await json(restAdmin)).type, "general_api_disabled");
    const restDefault = await request(apiHost, "/v1/console/variables", { headers: { cookie: cookies.owner } });
    assert.equal(restDefault.status, 403);
    assert.equal((await json(restDefault)).type, "general_api_disabled");
  } finally {
    await stmt("UPDATE platform_projects SET rest_enabled=1 WHERE id='console'").run();
  }
  const restored = await request(apiHost, "/v1/console/variables", { headers: { cookie: cookies.owner } });
  assert.equal(restored.status, 200, "the console project switches must be restored");
  passed("console_service_gates");

  process.stdout.write(
    JSON.stringify({ suite: "console-admin-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}