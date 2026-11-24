// Usage: node crates/fullboard/migration/fixtures/console-admin-proof.mjs <worker bundle> <local D1 persistence directory>
//
// Exercises the console/admin surface over the real worker bundle:
//   - console signup and email/password login, with the console session cookie
//   - an organization project read scoped by a confirmed console membership
//   - the alert unsubscribe page and one-click/JSON/DELETE mutations
//   - forged, expired, foreign-key and missing unsubscribe tokens
//   - a console redirect and the loop guard on the console host
//   - denials outside the console project and without the organization membership
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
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
const migrations = resolve(here, "../../worker/migrations");
const secret = "synthetic-console-admin-key";
const consoleUrl = "http://console.contract.example.com";
const apiHost = "api.contract.example.com";
const stamp = "2026-01-01T00:00:00.000+00:00";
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

  // 1. Console signup and login, with the console project's session cookie.
  const signup = await request(apiHost, "/v1/account", {
    method: "POST",
    body: { userId: "console-root", email: "root@example.com", password: "Synthetic-pass-1234", name: "Console Root" },
  });
  assert.equal(signup.status, 201, await signup.text());
  const login = await request(apiHost, "/v1/account/sessions/email", {
    method: "POST",
    body: { email: "root@example.com", password: "Synthetic-pass-1234" },
  });
  const loginBody = await login.text();
  assert.equal(login.status, 201, loginBody);
  const setCookie = login.headers.get("set-cookie") ?? "";
  const cookie = setCookie.match(/a_session_console=[^;]+/)?.[0];
  assert.ok(cookie, "login did not set the a_session_console cookie: " + setCookie);
  assert.equal(JSON.parse(loginBody).userId, "console-root");
  passed("console_signup_login_session");

  // 2. A confirmed console membership reads the organization's project.
  const hasMonitors = (await get("SELECT count(*) AS present FROM sqlite_master WHERE type='table' AND name='platform_monitors'")).present > 0;
  const seed = [
    stmt(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console',?,?,?,?)",
      "contract-team",
      "Contract Team",
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console',?,?,?,?,1,?,?,?,?)",
      "contract-member",
      "contract-team",
      "console-root",
      '["owner"]',
      stamp,
      stamp,
      stamp,
      stamp,
    ),
    stmt(
      "INSERT INTO platform_projects(id,display_name,project_metadata,services,rest_enabled,graphql_enabled,account_enabled,locale_enabled) VALUES(?,?,?,'{}',1,1,1,1)",
      "contract-project",
      "Contract Project",
      JSON.stringify({ teamId: "contract-team", $createdAt: stamp, $updatedAt: stamp }),
    ),
  ];
  if (hasMonitors) {
    seed.push(
      stmt(
        "INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,metric,comparator,threshold,window_seconds,cooldown_seconds,rules,created_at,updated_at) VALUES('contract-project',?,?,'usage','project','','network.requests','greaterThan',0,3600,3600,'[]',?,?)",
        "monitor-contract",
        "Contract Monitor",
        stamp,
        stamp,
      ),
    );
  }
  await db.batch(seed);
  const project = await request(apiHost, "/v1/organization/projects/contract-project", {
    headers: { cookie, "x-appwrite-organization": "contract-team" },
  });
  const projectBody = await project.json();
  assert.equal(project.status, 200, JSON.stringify(projectBody));
  assert.equal(projectBody.$id, "contract-project");
  assert.equal(projectBody.name, "Contract Project");
  assert.equal(projectBody.teamId, "contract-team");
  passed("organization_project_admin_read");

  // 3. The unsubscribe page and mutations, with a token bound to the signed-in user.
  const claims = { userId: "console-root", monitorId: "monitor-contract", type: "usage", purpose: "alerts_unsubscribe" };
  const valid = token(claims, secret);
  const page = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`);
  const pageBody = await page.json();
  assert.equal(page.status, 200, JSON.stringify(pageBody));
  assert.equal(pageBody.monitorName, hasMonitors ? "Contract Monitor" : "");
  assert.equal(pageBody.projectName, hasMonitors ? "Contract Project" : "");
  assert.equal(pageBody.type, "usage");
  assert.equal(pageBody.optOut, true);
  assert.equal(pageBody.monitor, false);
  assert.equal(pageBody.all, false);
  assert.deepEqual(Object.keys(pageBody).sort(), ["all", "monitor", "monitorName", "optOut", "projectName", "type"]);

  // RFC 8058 one-click carries the token in the query of a form post.
  const oneClick = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: undefined,
  });
  assert.equal(oneClick.status, 204, await oneClick.text());
  assert.equal(await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console','console-root')").then((row) => row.value), '["monitor-contract"]');

  const jsonPost = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid } });
  assert.equal(jsonPost.status, 204, await jsonPost.text());
  assert.equal((await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`).then((response) => response.json())).monitor, true);

  const allPost = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid, scope: "all" } });
  assert.equal(allPost.status, 204, await allPost.text());
  const allPage = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`).then((response) => response.json());
  assert.equal(allPage.all, true);
  assert.equal(allPage.monitor, true);
  assert.deepEqual(JSON.parse((await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console','console-root')")).value), ["monitor-contract", "type:usage"]);

  const allDelete = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "DELETE", body: { token: valid, scope: "all" } });
  assert.equal(allDelete.status, 204, await allDelete.text());
  const monitorDelete = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "DELETE", body: { token: valid } });
  assert.equal(monitorDelete.status, 204, await monitorDelete.text());
  assert.deepEqual(JSON.parse((await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console','console-root')")).value), []);
  if (hasMonitors) {
    await stmt("DELETE FROM platform_monitors WHERE (project_id,id)=('contract-project','monitor-contract')").run();
  }
  const deletedPage = await request(apiHost, `/v1/console/alerts/unsubscribe?project=console&token=${encodeURIComponent(valid)}`).then((response) => response.json());
  assert.equal(deletedPage.monitorName, "");
  assert.equal(deletedPage.projectName, "");
  assert.equal(deletedPage.type, "usage");
  passed("alert_unsubscribe_valid_links");

  // 4. Forged, expired, foreign-key, missing tokens and invalid scopes change nothing.
  const forged = (() => {
    const [head, , signature] = valid.split(".");
    return head + "." + b64url({ ...claims, iat: Math.floor(Date.now() / 1000), exp: Math.floor(Date.now() / 1000) + 3600, monitorId: "monitor-other" }) + "." + signature;
  })();
  const expired = token(claims, secret, -60);
  const foreign = token(claims, "another-secret");
  for (const [name, invalid] of [["tampered", forged], ["expired", expired], ["foreign", foreign], ["missing", ""]]) {
    for (const method of ["GET", "POST"]) {
      const response = await request(
        apiHost,
        `/v1/console/alerts/unsubscribe?project=console${invalid ? "&token=" + encodeURIComponent(invalid) : ""}`,
        { method, body: method === "POST" ? {} : undefined },
      );
      assert.equal(response.status, 401, name + " " + method);
      assert.equal((await response.json()).type, "user_invalid_token", name + " " + method);
    }
  }
  const badScope = await request(apiHost, "/v1/console/alerts/unsubscribe", { method: "POST", body: { token: valid, scope: "everything" } });
  assert.equal(badScope.status, 400);
  assert.equal((await badScope.json()).type, "general_argument_invalid");
  assert.deepEqual(JSON.parse((await get("SELECT alerts_unsubscribed AS value FROM platform_users WHERE (project_id,id)=('console','console-root')")).value), []);
  passed("alert_unsubscribe_invalid_links");

  // 5. Redirects re-encode the query, carry the console web headers, and never loop.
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
  assert.equal((await loop.json()).type, "general_route_not_found");
  passed("console_redirects");

  // 6. Denials keep the console tenant boundary and the organization membership check.
  const foreignProject = await request(apiHost, "/v1/console/variables", { project: "contract-project" });
  assert.equal(foreignProject.status, 401);
  assert.equal((await foreignProject.json()).type, "general_access_forbidden");
  const noSession = await request(apiHost, "/v1/console/variables");
  assert.equal(noSession.status, 401);
  assert.equal((await noSession.json()).type, "general_unauthorized_scope");
  const withMembership = await request(apiHost, "/v1/organization/projects/contract-project", {
    headers: { cookie, "x-appwrite-organization": "contract-team" },
  });
  assert.equal(withMembership.status, 200);
  const otherTeam = await request(apiHost, "/v1/organization/projects/contract-project", {
    headers: { cookie, "x-appwrite-organization": "another-team" },
  });
  assert.equal(otherTeam.status, 404);
  assert.equal((await otherTeam.json()).type, "team_not_found");
  const missingCookie = await request(apiHost, "/v1/organization/projects/contract-project", {
    headers: { "x-appwrite-organization": "contract-team" },
  });
  assert.equal(missingCookie.status, 401);
  passed("console_denials");

  // 7. The default email template route serves the reference model.
  const template = await request(apiHost, "/v1/console/templates/email/recovery?locale=en");
  assert.equal(template.status, 200);
  const templateBody = await template.json();
  assert.equal(templateBody.templateId, "recovery");
  assert.equal(templateBody.locale, "en");
  assert.equal(templateBody.subject, "Password Reset for {{project}}");
  assert.match(templateBody.message, /Follow this link to reset your/);
  assert.equal(templateBody.senderEmail, "");
  const badTemplate = await request(apiHost, "/v1/console/templates/email/unknown");
  assert.equal(badTemplate.status, 400);
  assert.equal((await badTemplate.json()).type, "general_argument_invalid");
  passed("console_email_template");

  process.stdout.write(
    JSON.stringify({ suite: "console-admin-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}