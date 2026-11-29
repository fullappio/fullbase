// Usage: node crates/fullboard/migration/fixtures/compute-execution-proof.mjs <worker source directory> <fresh local D1 state directory>; needs the Worker source (entry.mjs plus migrations/), not a bundle, and replays the migrations itself.
import assert from "node:assert/strict";
import { createHash, createHmac, randomBytes } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { setTimeout as wait } from "node:timers/promises";
import { storeModules } from "./worker-harness.mjs";

const [workerDirectory, dataDirectory] = process.argv.slice(2);
if (!workerDirectory || !dataDirectory) {
  throw new Error(
    "Usage: node compute-execution-proof.mjs <worker directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = new URL(".", import.meta.url).pathname;
const projectA = "compute-proof-a";
const projectB = "compute-proof-b";
const key = "standard_synthetic_compute_proof";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (id) => scenarios.push({ id: "compute-execution-proof:" + id, status: "passed" });
let outboundRequests = 0;
const internetRequests = [];

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(workerDirectory, "entry.mjs") },
      ...storeModules(workerDirectory),
      { type: "ESModule", path: resolve(workerDirectory, "build/worker/shim.mjs") },
      { type: "ESModule", path: resolve(workerDirectory, "build/index.js") },
      { type: "CompiledWasm", path: resolve(workerDirectory, "build/index_bg.wasm") },
    ],
    modulesRoot: workerDirectory,
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "compute-proof-events" },
    queueConsumers: { "compute-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    workerLoaders: { COMPUTE_LOADER: {} },
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-compute-proof-key",
      _APP_DOMAIN: "127.0.0.1",
      _APP_DOMAIN_SITES: "compute.example.com",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_MAINTENANCE_RETENTION_EXECUTION: "3155760000",
      _APP_FUNCTIONS_TIMEOUT: "900",
      _APP_SITES_TIMEOUT: "30",
      _APP_COMPUTE_SIZE_LIMIT: "1024",
      _APP_FUNCTIONS_RUNTIMES: "node-22",
      _APP_SITES_RUNTIMES: "node-22",
      _APP_TEMPLATE_FIXTURE_ORIGIN: "http://template.test",
      _APP_VCS_FIXTURE_ORIGIN: "http://vcs.test",
      _APP_VCS_FIXTURE_ACCESS_TOKEN: "synthetic-vcs-token",
      _APP_JOBS_SECRET: "synthetic-jobs-secret",
      _APP_COMPUTE_LEASE_MS: "400",
      _APP_COMPUTE_BUILD_FIXTURE_DELAY_MS: "900",
    },
    outboundService(request) {
      const url = new URL(request.url);
      if (url.hostname === "template.test") {
        if (url.pathname === "/acme/templates/tar.gz/main") {
          return new Response(templateArchive(), { headers: { "content-type": "application/gzip" } });
        }
        return new Response("Not found", { status: 404 });
      }
      if (url.hostname === "vcs.test") {
        const path = url.pathname;
        if (path === "/repositories/555") {
          return Response.json({ name: "widgets", full_name: "acme/widgets", owner: { login: "acme" } });
        }
        if (path === "/api/v4/projects/1001") {
          return Response.json({
            name: "gl-repo",
            path: "gl-repo",
            path_with_namespace: "acme/gl-repo",
            namespace: { full_path: "acme" },
          });
        }
        if (path === "/api/v1/repositories/1002") {
          return Response.json({ name: "gt-repo", owner: { login: "acme" } });
        }
        if (
          path === "/repos/acme/widgets/tarball/main" ||
          path.includes("/repository/archive.tar.gz") ||
          path === "/api/v1/repos/acme/gt-repo/archive/main.tar.gz" ||
          path === "/acme/bb-repo/get/main.tar.gz"
        ) {
          return new Response(templateArchive(), { headers: { "content-type": "application/gzip" } });
        }
        return new Response("Not found", { status: 404 });
      }
      if (url.hostname === "egress.example.net") {
        internetRequests.push({ method: request.method, path: url.pathname + url.search, project: request.headers.get("x-appwrite-project") });
        return Response.json({ reached: "internet", path: url.pathname });
      }
      outboundRequests += 1;
      return new Response("Outbound traffic disabled", { status: 503 });
    },
  }),
);

const digest = (value) => createHash("sha256").update(value).digest("hex");
const iso = (milliseconds) => new Date(milliseconds).toISOString();

// D1's exec() runs one newline-separated query per line, so replay migrations through
// prepare(). Depth and CASE tracking keep trigger bodies and their inner semicolons intact.
function sqlStatements(sql) {
  const statements = [];
  let current = "";
  let depth = 0;
  let cases = 0;
  let quote = null;
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote) {
      current += character;
      if (character === quote) {
        if (sql[index + 1] === quote) {
          current += sql[index + 1];
          index += 1;
        } else {
          quote = null;
        }
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      current += character;
      continue;
    }
    if (sql.startsWith("--", index)) {
      const end = sql.indexOf("\n", index);
      index = end < 0 ? sql.length : end;
      continue;
    }
    if (/[A-Za-z_]/.test(character)) {
      let end = index;
      while (end < sql.length && /[A-Za-z0-9_]/.test(sql[end])) end += 1;
      const word = sql.slice(index, end).toUpperCase();
      current += sql.slice(index, end);
      index = end - 1;
      if (word === "BEGIN") depth += 1;
      else if (word === "CASE") cases += 1;
      else if (word === "END") cases > 0 ? (cases -= 1) : (depth -= 1);
      continue;
    }
    current += character;
    if (character === ";" && depth <= 0) {
      if (current.trim()) statements.push(current.trim());
      current = "";
    }
  }
  if (current.trim()) statements.push(current.trim());
  return statements;
}

function functionProgram() {
  return `let calls = 0;
export default {
    async fetch(request, env) {
      const url = new URL(request.url);
      const api = env.APPWRITE_FUNCTION_API_ENDPOINT;
      const headers = { "x-appwrite-project": env.APPWRITE_FUNCTION_PROJECT_ID, "x-appwrite-key": request.headers.get("x-appwrite-key") };
      if (url.pathname === "/internet") {
        const outside = await fetch("https://egress.example.net/hello?from=guest", { headers: { "x-appwrite-project": env.APPWRITE_FUNCTION_PROJECT_ID } });
        return Response.json({ status: outside.status, body: await outside.json() });
      }
      if (url.pathname === "/gateway-guards") {
        const other = env.APPWRITE_FUNCTION_PROJECT_ID === "${projectA}" ? "${projectB}" : "${projectA}";
        const rejected = [];
        for (const [target, supplied] of [
          [api + "/users", { ...headers, "x-appwrite-project": other }],
          [api + "/users?project=" + other + "&project=" + env.APPWRITE_FUNCTION_PROJECT_ID, headers],
          [api + "/users?mode=admin", headers],
          [api + "/projects", headers],
          [new URL(api).origin + "/outside-v1", headers],
          ["http://127.0.0.1:1/v1/users", headers],
          ["http://169.254.169.254/latest/meta-data", headers],
          ["http://localhost:8787/v1/users", headers],
        ]) {
          rejected.push((await fetch(target, { headers: supplied })).status);
        }
        return Response.json({ rejected });
      }
      if (url.pathname === "/fail") throw new Error("guest failure");
      if (url.pathname === "/sleep") { await new Promise((resolve) => setTimeout(resolve, 5000)); }
      const read = await fetch(api + "/users", { headers });
      const body = await read.json();
      return Response.json({
        project: env.APPWRITE_FUNCTION_PROJECT_ID,
        deployment: env.APPWRITE_FUNCTION_DEPLOYMENT,
        trigger: request.headers.get("x-appwrite-trigger"),
        user: request.headers.get("x-appwrite-user-id"),
        data: await request.text(),
        legacy: ["APPWRITE_FUNCTION_TRIGGER", "APPWRITE_FUNCTION_USER_ID", "APPWRITE_FUNCTION_JWT", "APPWRITE_FUNCTION_DATA"].filter((name) => name in env),
        greeting: env.GREETING,
        shared: env.SHARED,
        read: read.status,
        total: body.total,
        path: url.pathname,
        query: url.search,
        method: request.method,
        execution: request.headers.get("x-appwrite-execution-id"),
        calls: ++calls,
      });
    }
  }`;
}

function siteProgram() {
  return `export default {
    async fetch(request, env) {
      return Response.json({
        site: env.APPWRITE_SITE_ID,
        project: env.APPWRITE_SITE_PROJECT_ID,
        deployment: env.APPWRITE_SITE_DEPLOYMENT,
        runtime: env.APPWRITE_SITE_RUNTIME_NAME,
        path: new URL(request.url).pathname,
      });
    }
  }`;
}

let db;
let r2;

async function api(project, method, path, { body, json, status = 200, headers = {} } = {}) {
  const requestHeaders = { "x-appwrite-project": project, "x-appwrite-key": key, ...headers };
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: requestHeaders, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path} for ${project}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { response, body: text ? JSON.parse(text) : null };
}

async function siteGet(host, path) {
  return runtime.dispatchFetch(`http://${host}${path}`, { redirect: "manual" });
}

async function seedSchema() {
  const present = await db
    .prepare("SELECT count(*) AS total FROM sqlite_master WHERE type='table' AND name='platform_projects'")
    .first();
  if (present.total !== 0) return;
  const directory = resolve(workerDirectory, "migrations");
  for (const file of readdirSync(directory).sort()) {
    for (const statement of sqlStatements(readFileSync(resolve(directory, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
}

async function seedProject(project) {
  await db
    .prepare("INSERT INTO platform_projects(id,services) VALUES(?,?)")
    .bind(project, '{"functions":true,"sites":true,"proxy":true}')
    .run();
  await db
    .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
    .bind(
      project,
      digest(key),
      JSON.stringify([
        "functions.read",
        "functions.write",
        "sites.read",
        "sites.write",
        "executions.read",
        "executions.write",
        "log.read",
        "log.write",
      ]),
    )
    .run();
}

async function seedResource(project, kind, id, sequence, { active = "", timeout = 30, document = {} } = {}) {
  const model = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    runtime: "node-22",
    version: "v5",
    runtimeSpecification: "s-1vcpu-512mb",
    buildRuntime: "node-22",
    buildSpecification: "s-1vcpu-512mb",
    entrypoint: "index.js",
    commands: "",
    installCommand: "",
    buildCommand: "",
    outputDirectory: "",
    adapter: "",
    fallbackFile: "",
    scopes: ["users.read"],
    logging: false,
    live: true,
    ...document,
  };
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document) VALUES(?,?,?,?,?,1,?,?,?)",
    )
    .bind(project, kind, id, sequence, active, timeout, JSON.stringify(["any"]), JSON.stringify(model))
    .run();
}

async function seedDeployment(
  project,
  kind,
  resource,
  resourceSequence,
  id,
  sequence,
  { status = "ready", adapter = "", program = functionProgram(), document = {}, installation = "", branch = "", bundle = true } = {},
) {
  const model = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    resourceId: resource,
    resourceType: kind + "s",
    status,
    type: installation ? "vcs" : "manual",
    entrypoint: "index.js",
    buildLogs: "",
    activate: false,
    ...document,
  };
  await db
    .prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,provider_branch,installation_id,status,adapter,fallback_file,document,runtime_metadata) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      id,
      kind,
      resource,
      resourceSequence,
      sequence,
      Date.parse(stamp),
      branch,
      installation,
      status,
      adapter,
      "",
      JSON.stringify(model),
      "{}",
    )
    .run();
  if (!bundle) return null;
  const bytes = Buffer.from(JSON.stringify({ mainModule: "worker.js", modules: { "worker.js": { js: program } } }));
  const sha = digest(bytes);
  await r2.put(`worker-deployments/${project}/${kind}/${resource}/${id}/${sha}.json`, bytes);
  await db
    .prepare(
      "INSERT INTO platform_compute_worker_bundles(project_id,deployment_id,deployment_sequence,resource_kind,resource_id,resource_sequence,digest,byte_length) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(project, id, sequence, kind, resource, resourceSequence, sha, bytes.length)
    .run();
  return sha;
}

async function seedVariable(project, kind, resource, sequence, id, name, value) {
  await db
    .prepare(
      "INSERT INTO platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,id,key,description,secret,value,created_at,updated_at) VALUES(?,?,?,?,?,?,'',0,?,?,?)",
    )
    .bind(project, kind, resource, kind === "project" ? "" : sequence, id, name, value, stamp, stamp)
    .run();
}

async function seedRule(project, id, domain, kind, resource, { deployment, deploymentSequence, resourceSequence, trigger = "manual", branch = "" }) {
  const model = {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    domain,
    type: "deployment",
    trigger,
    status: "verified",
    deploymentId: deployment,
    deploymentVcsProviderBranch: branch,
    deploymentResourceType: kind,
    deploymentResourceId: resource,
    certificateId: "",
    search: "",
    owner: "Appwrite",
    region: "",
  };
  await db
    .prepare("INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document) VALUES(?,?,?,1,?,?)")
    .bind(
      project,
      id,
      domain,
      JSON.stringify({ deploymentInternalId: deploymentSequence, deploymentResourceInternalId: resourceSequence }),
      JSON.stringify(model),
    )
    .run();
}

async function waitFor(label, operation, accept, timeout = 30_000) {
  const deadline = Date.now() + timeout;
  do {
    const value = await operation();
    if (accept(value)) return value;
    await wait(100);
  } while (Date.now() < deadline);
  throw new Error("Timed out waiting for " + label);
}

function executionRow(project, id) {
  return db
    .prepare("SELECT response FROM platform_function_executions WHERE (project_id,id)=(?,?)")
    .bind(project, id)
    .first();
}

function multipart(fields, file) {
  const boundary = "fullboard-compute-proof-boundary";
  const parts = [];
  for (const [name, value] of Object.entries(fields)) {
    parts.push(Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="${name}"\r\n\r\n${value}\r\n`));
  }
  parts.push(
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="code"; filename="${file.filename}"\r\nContent-Type: application/gzip\r\n\r\n`,
    ),
  );
  parts.push(file.bytes, Buffer.from(`\r\n--${boundary}--\r\n`));
  return { body: Buffer.concat(parts), contentType: `multipart/form-data; boundary=${boundary}` };
}

async function upload(project, resource, kind, file, fields = {}) {
  const body = multipart({ entrypoint: "index.js", activate: "false", ...fields }, file);
  return runtime.dispatchFetch(`http://127.0.0.1/v1/${kind === "function" ? "functions" : "sites"}/${resource}/deployments`, {
    method: "POST",
    headers: { "x-appwrite-project": project, "x-appwrite-key": key, "content-type": body.contentType },
    body: body.body,
  });
}

function tarEntry(name, bytes) {
  const header = Buffer.alloc(512);
  header.write(name, 0, 100, "utf8");
  header.write("0000644\0", 100, "ascii");
  header.write("0000000\0", 108, "ascii");
  header.write("0000000\0", 116, "ascii");
  header.write(`${bytes.length.toString(8).padStart(11, "0")}\0`, 124, "ascii");
  header.write(`${Math.floor(Date.now() / 1000).toString(8).padStart(11, "0")}\0`, 136, "ascii");
  header.write("        ", 148, "ascii");
  header.write("0", 156, "ascii");
  header.write("ustar\0", 257, "ascii");
  let sum = 0;
  for (const byte of header) sum += byte;
  header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, "ascii");
  const padding = Buffer.alloc((512 - (bytes.length % 512)) % 512);
  return Buffer.concat([header, bytes, padding]);
}

function templateArchive() {
  return gzipSync(
    Buffer.concat([
      tarEntry(
        "templates-main/app/index.js",
        Buffer.from("module.exports = { fetch() { return Response.json({ template: true }); } };"),
      ),
      Buffer.alloc(1024),
    ]),
  );
}

function jobsSignature(body) {
  return "sha256=" + createHmac("sha256", "synthetic-jobs-secret").update(body).digest("hex");
}

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("BUILDS");
  const queue = await runtime.getQueueProducer("EVENTS");
  await seedSchema();
  await db.prepare("DELETE FROM platform_projects WHERE id IN (?,?)").bind(projectA, projectB).run();
  await seedProject(projectA);
  await seedProject(projectB);

  for (const project of [projectA, projectB]) {
    await seedResource(project, "function", "worker-function", "1", { active: "worker-active" });
    await seedDeployment(project, "function", "worker-function", "1", "worker-active", "1");
    await seedVariable(project, "project", "", "", "project-shared", "SHARED", "project-value");
    await seedVariable(project, "project", "", "", "project-greeting", "GREETING", "project-greeting");
    await seedVariable(project, "function", "worker-function", "1", "function-greeting", "GREETING", "function-greeting");
  }
  // A function left on the retired v2 contract (only an old import could store one).
  await seedResource(projectA, "function", "legacy-v2-function", "1", { active: "legacy-active", document: { version: "v2" } });
  await seedDeployment(projectA, "function", "legacy-v2-function", "1", "legacy-active", "1");
  await seedResource(projectA, "function", "worker-site", "1", { active: "site-active" });
  await seedResource(projectB, "function", "worker-site", "1", { active: "site-active" });
  await seedRule(projectB, "rule-compute-b", "compute-proof-b.compute.example.com", "function", "worker-function", {
    deployment: "worker-active",
    deploymentSequence: "1",
    resourceSequence: "1",
  });

  const installation = (project, id, provider, providerInstallationId) =>
    db
      .prepare(
        "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization,personal,access_token,refresh_token,access_token_expiry_ms,review_new_repositories,created_at,updated_at) VALUES(?,?,?,?,?,0,'','',NULL,0,?,?)",
      )
      .bind(project, id, provider, providerInstallationId, "acme", stamp, stamp);
  await db.batch([
    installation(projectA, "vcs-gh", "github", "555"),
    installation(projectA, "vcs-gl", "gitlab", "gl-1001"),
    installation(projectA, "vcs-gt", "gitea", "gt-1002"),
    installation(projectA, "vcs-bb", "bitbucket", "bb-acme"),
    installation(projectA, "vcs-entire", "entire", "en-1"),
    installation(projectA, "vcs-origin", "origin", "or-1"),
  ]);
  for (const [resource, installationId, repositoryId] of [
    ["vcs-github", "vcs-gh", "555"],
    ["vcs-gitlab", "vcs-gl", "1001"],
    ["vcs-gitea", "vcs-gt", "1002"],
    ["vcs-bitbucket", "vcs-bb", "acme/bb-repo"],
    ["vcs-entire", "vcs-entire", "en-repo"],
    ["vcs-origin", "vcs-origin", "or-repo"],
  ]) {
    await seedResource(projectA, "function", resource, "1", {
      document: {
        installationId,
        providerRepositoryId: repositoryId,
        providerBranch: "main",
        providerRootDirectory: "app",
      },
    });
  }

  for (const [project, resource] of [
    [projectA, "worker-site"],
    [projectB, "worker-site"],
  ]) {
    await seedResource(project, "site", resource, "1", {
      active: "site-active",
      document: { framework: "other", runtimeSpecification: "s-1vcpu-512mb", buildRuntime: "node-22" },
    });
    await seedDeployment(project, "site", resource, "1", "site-active", "1", { program: siteProgram(), document: { activate: true } });
    await seedRule(project, `${project}-site`, `sites-${project}.compute.example.com`, "site", resource, {
      deployment: "site-active",
      deploymentSequence: "1",
      resourceSequence: "1",
    });
  }

  // --- Execution lifecycle: synchronous success -------------------------------------------
  const sync = await api(projectA, "POST", "/functions/worker-function/executions", {
    status: 201,
    json: { method: "POST", path: "/hello?x=1", body: "payload" },
  });
  const syncExecution = sync.body;
  assert.ok(
    syncExecution.responseHeaders.some(
      (header) => header.name === "x-appwrite-execution-id" && header.value === syncExecution.$id,
    ),
  );
  assert.equal(syncExecution.status, "completed");
  assert.equal(syncExecution.responseStatusCode, 200);
  assert.equal(syncExecution.trigger, "http");
  assert.equal(syncExecution.deploymentId, "worker-active");
  assert.equal(syncExecution.requestPath, "/hello?x=1");
  assert.equal(syncExecution.requestMethod, "POST");
  assert.equal(syncExecution.logs, "");
  assert.equal(syncExecution.errors, "");
  assert.ok(
    syncExecution.requestHeaders.every((header) =>
      ["content-type", "agent", "content-length", "host", "x-appwrite-client-ip"].includes(header.name),
    ),
  );
  const syncBody = JSON.parse(syncExecution.responseBody);
  assert.equal(syncBody.project, projectA);
  assert.equal(syncBody.deployment, "worker-active");
  assert.equal(syncBody.trigger, "http");
  assert.equal(syncBody.user, "");
  assert.equal(syncBody.data, "payload");
  assert.deepEqual(syncBody.legacy, [], "no v2 contract variable reaches a function");
  assert.equal(syncBody.greeting, "function-greeting");
  assert.equal(syncBody.shared, "project-value");
  assert.equal(syncBody.read, 200);
  assert.equal(syncBody.total, 0);
  assert.equal(syncBody.method, "POST");
  assert.equal(syncBody.execution, syncExecution.$id);

  const readBack = await api(projectA, "GET", `/functions/worker-function/executions/${syncExecution.$id}`);
  assert.equal(readBack.body.status, "completed");
  assert.equal(readBack.body.resourceId, "worker-function");
  assert.equal(readBack.body.deploymentId, "worker-active");
  const listed = await api(projectA, "GET", "/functions/worker-function/executions");
  assert.ok(listed.body.total >= 1);
  assert.ok(listed.body.executions.some((execution) => execution.$id === syncExecution.$id));
  const stored = await executionRow(projectA, syncExecution.$id);
  assert.equal(JSON.parse(stored.response).status, "completed");
  passed("execution_sync_success");

  // --- One Dynamic Worker per deployment and environment --------------------------------
  // Cloudflare bills each distinct Dynamic Worker once a day; `load(code)` made one per
  // call. Two identical calls must reach the same running guest (its module counter
  // goes on), and a changed environment must start a new one (the counter restarts).
  const calls = async () => {
    const execution = await api(projectA, "POST", "/functions/worker-function/executions", {
      status: 201,
      json: { method: "POST", path: "/calls", body: "same-payload" },
    });
    assert.equal(execution.body.status, "completed");
    return JSON.parse(execution.body.responseBody).calls;
  };
  const firstCall = await calls();
  assert.equal(await calls(), firstCall + 1, "a second identical call reuses the deployment's Dynamic Worker");
  await seedVariable(projectA, "function", "worker-function", "1", "function-rotation", "ROTATION", "one");
  assert.equal(await calls(), 1, "a changed variable starts a new Dynamic Worker, never the old environment");
  passed("execution_reuses_one_dynamic_worker");

  // --- The v2 function contract is retired: such a function never runs -----------------
  const legacy = await api(projectA, "POST", "/functions/legacy-v2-function/executions", {
    status: 404,
    json: { method: "POST", path: "/hello", body: "payload" },
  });
  assert.equal(legacy.body.type, "function_runtime_unsupported", "a v2 function is refused, never run");
  assert.match(legacy.body.message, /v2 runtime contract/);
  const legacyExecutions = await api(projectA, "GET", "/functions/legacy-v2-function/executions");
  assert.equal(legacyExecutions.body.total, 0, "a refused v2 call leaves no execution behind");
  passed("execution_refuses_v2_contract");

  // --- Execution lifecycle: a throwing guest persists a failure ---------------------------
  const failedSync = await api(projectA, "POST", "/functions/worker-function/executions", {
    status: 201,
    json: { method: "GET", path: "/fail" },
  });
  assert.equal(failedSync.body.status, "failed");
  assert.equal(failedSync.body.responseStatusCode, 500);
  const failedRead = await api(projectA, "GET", `/functions/worker-function/executions/${failedSync.body.$id}`);
  assert.equal(failedRead.body.status, "failed");
  assert.equal(failedRead.body.responseStatusCode, 500);
  assert.equal(JSON.parse((await executionRow(projectA, failedSync.body.$id)).response).status, "failed");
  passed("execution_failure_persisted");

  // --- Execution lifecycle: asynchronous timeout ------------------------------------------
  await db
    .prepare("UPDATE platform_compute_resources SET request_timeout_seconds=1 WHERE (project_id,kind,id)=(?,?,?)")
    .bind(projectA, "function", "worker-function")
    .run();
  const timed = await api(projectA, "POST", "/functions/worker-function/executions", {
    status: 202,
    json: { method: "GET", path: "/sleep", async: true },
  });
  assert.equal(timed.body.status, "waiting");
  const timedResult = await waitFor(
    "asynchronous timeout",
    async () => (await api(projectA, "GET", `/functions/worker-function/executions/${timed.body.$id}`)).body,
    (execution) => execution.status === "failed",
  );
  assert.equal(timedResult.status, "failed");
  assert.match(timedResult.errors, /timed out/i);
  assert.equal(timedResult.logs, "");
  await db
    .prepare("UPDATE platform_compute_resources SET request_timeout_seconds=30 WHERE (project_id,kind,id)=(?,?,?)")
    .bind(projectA, "function", "worker-function")
    .run();
  passed("execution_async_timeout");

  // --- Scheduled execution ----------------------------------------------------------------
  const scheduledAt = new Date(Math.ceil((Date.now() + 180_000) / 60_000) * 60_000).toISOString();
  const scheduled = await api(projectA, "POST", "/functions/worker-function/executions", {
    status: 202,
    json: { method: "POST", path: "/", async: true, scheduledAt },
  });
  assert.equal(scheduled.body.status, "scheduled");
  assert.equal(scheduled.body.trigger, "schedule");
  assert.equal(new Date(scheduled.body.scheduledAt).toISOString(), scheduledAt);
  const queued = await db
    .prepare("SELECT due_at_ms,started_at_ms FROM platform_function_jobs WHERE (project_id,execution_id)=(?,?)")
    .bind(projectA, scheduled.body.$id)
    .first();
  assert.equal(queued.started_at_ms, null);
  assert.equal(queued.due_at_ms, Date.parse(scheduledAt));
  await db
    .prepare("UPDATE platform_function_jobs SET due_at_ms=unixepoch('subsec')*1000 WHERE (project_id,execution_id)=(?,?)")
    .bind(projectA, scheduled.body.$id)
    .run();
  const cron = await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  assert.equal(cron.outcome, "ok");
  const scheduledResult = await waitFor(
    "scheduled execution",
    async () => (await api(projectA, "GET", `/functions/worker-function/executions/${scheduled.body.$id}`)).body,
    (execution) => execution.status === "completed",
  );
  assert.equal(scheduledResult.trigger, "schedule");
  assert.equal(scheduledResult.status, "completed");
  assert.equal(scheduledResult.responseStatusCode, 200);
  // The reference functions worker records the status and headers of a queued
  // run but never its body (src/Appwrite/Platform/Workers/Functions.php:497-503,
  // 800-815), so a scheduled execution keeps `responseBody` empty.
  assert.equal(scheduledResult.responseBody, "");
  assert.equal((await db
    .prepare("SELECT count(*) AS total FROM platform_function_jobs WHERE (project_id,execution_id)=(?,?)")
    .bind(projectA, scheduled.body.$id)
    .first()).total, 0, "a finished job is removed");
  passed("execution_scheduled_run");

  const cancelledAt = new Date(Math.ceil((Date.now() + 180_000) / 60_000) * 60_000).toISOString();
  const cancelled = await api(projectA, "POST", "/functions/worker-function/executions", {
    status: 202,
    json: { method: "POST", path: "/", async: true, scheduledAt: cancelledAt },
  });
  assert.equal(cancelled.body.status, "scheduled");
  await api(projectA, "DELETE", `/functions/worker-function/executions/${cancelled.body.$id}`, { status: 204 });
  await api(projectA, "GET", `/functions/worker-function/executions/${cancelled.body.$id}`, { status: 404 });
  passed("execution_scheduled_cancel");

  // --- Project isolation and deletion -----------------------------------------------------
  await api(projectB, "GET", `/functions/worker-function/executions/${syncExecution.$id}`, { status: 404 });
  await api(projectB, "DELETE", `/functions/worker-function/executions/${failedSync.body.$id}`, { status: 404 });
  await api(projectA, "DELETE", `/functions/worker-function/executions/${syncExecution.$id}`, { status: 204 });
  await api(projectA, "GET", `/functions/worker-function/executions/${syncExecution.$id}`, { status: 404 });
  assert.equal(await executionRow(projectA, syncExecution.$id), null);
  passed("execution_isolation_and_delete");

  // --- Domain execution through the runtime gateway ---------------------------------------
  // The build lifecycle tests cancel or replace building deployments for this
  // resource, so the pending fallback deployment is seeded immediately before
  // the domain checks that need it.
  await seedDeployment(projectA, "function", "worker-function", "1", "worker-next", "2", {
    status: "building",
    bundle: false,
    document: { buildLogs: "Queued build.\n" },
  });
  await seedRule(projectA, "rule-compute-a", "compute-proof-a.compute.example.com", "function", "worker-function", {
    deployment: "worker-next",
    deploymentSequence: "2",
    resourceSequence: "1",
  });
  const domain = await siteGet("compute-proof-a.compute.example.com", "/gateway-call?q=1");
  if (domain.status !== 200) {
    console.error("compute domain", domain.status, await domain.clone().text());
  }
  assert.equal(domain.status, 200);
  const domainExecution = domain.headers.get("x-appwrite-execution-id");
  assert.ok(domainExecution);
  assert.equal(domain.headers.get("CDN-Cache-Control"), "no-store");
  const domainBody = await domain.json();
  assert.equal(domainBody.project, projectA);
  assert.equal(domainBody.deployment, "worker-active", "the pending pinned build does not replace the active deployment");
  assert.equal(domainBody.read, 200);
  assert.equal(domainBody.total, 0);
  assert.equal(domainBody.path, "/gateway-call");
  assert.equal(domainBody.query, "?q=1");
  assert.equal(domainBody.method, "GET");
  assert.equal(domainBody.execution, domainExecution);
  const domainRecord = await waitFor(
    "domain execution record",
    async () => (await api(projectA, "GET", `/functions/worker-function/executions/${domainExecution}`)).body,
    (execution) => execution.status === "completed",
  );
  assert.equal(domainRecord.deploymentId, "worker-active");
  assert.equal(domainRecord.requestPath, "/gateway-call?q=1");
  assert.equal(domainRecord.responseStatusCode, 200);
  assert.equal(domainRecord.trigger, "http");
  const rule = await db
    .prepare("SELECT document FROM platform_proxy_rules WHERE (project_id,id)=(?,?)")
    .bind(projectA, "rule-compute-a")
    .first();
  assert.equal(JSON.parse(rule.document).deploymentId, "worker-next", "resolution never rewrites the rule");
  passed("runtime_gateway_call_and_domain_fallback");

  const identity = await siteGet("compute-proof-b.compute.example.com", "/identity");
  assert.equal(identity.status, 200);
  const identityBody = await identity.json();
  assert.equal(identityBody.project, projectB);
  assert.equal(identityBody.deployment, "worker-active");
  assert.equal(identityBody.greeting, "function-greeting");
  assert.equal(identityBody.shared, "project-value");
  passed("runtime_project_isolation");

  const guards = await siteGet("compute-proof-a.compute.example.com", "/gateway-guards");
  assert.equal(guards.status, 200);
  assert.deepEqual(await guards.json(), { rejected: [403, 403, 403, 403, 403, 403, 403, 403] });
  assert.equal(outboundRequests, 0, "refused destinations never open an external connection");
  passed("runtime_gateway_denials");

  const internet = await siteGet("compute-proof-a.compute.example.com", "/internet");
  assert.equal(internet.status, 200);
  assert.deepEqual(await internet.json(), { status: 200, body: { reached: "internet", path: "/hello" } });
  assert.deepEqual(internetRequests, [{ method: "GET", path: "/hello?from=guest", project: projectA }]);
  passed("runtime_gateway_internet_egress");

  // --- SSR site execution and request logs ------------------------------------------------
  const site = await siteGet("sites-compute-proof-a.compute.example.com", "/page?x=1");
  assert.equal(site.status, 200);
  const logId = site.headers.get("x-appwrite-log-id");
  assert.ok(logId);
  assert.deepEqual(await site.json(), {
    site: "worker-site",
    project: projectA,
    deployment: "site-active",
    runtime: "Node.js",
    path: "/page",
  });
  const log = await api(projectA, "GET", `/sites/worker-site/logs/${logId}`);
  assert.equal(log.body.resourceId, "worker-site");
  assert.equal(log.body.deploymentId, "site-active");
  assert.equal(log.body.requestPath, "/page?x=1");
  assert.equal(log.body.responseStatusCode, 200);
  assert.equal(log.body.status, "completed");
  const logList = await api(projectA, "GET", "/sites/worker-site/logs");
  assert.ok(logList.body.executions.some((entry) => entry.$id === logId));
  await api(projectB, "GET", `/sites/worker-site/logs/${logId}`, { status: 404 });
  passed("site_execution_logs");

  // --- Build quota and native build failure logs ------------------------------------------
  const oversized = gzipSync(randomBytes(8192));
  const rejected = await upload(projectA, "worker-function", "function", { filename: "large.tar.gz", bytes: oversized });
  assert.equal(rejected.status, 400);
  assert.equal((await rejected.json()).type, "deployment_invalid_file_size");
  assert.equal(
    (await db
      .prepare("SELECT count(*) AS total FROM platform_compute_deployments WHERE project_id=? AND status='waiting'")
      .bind(projectA)
      .first()).total,
    0,
    "a rejected upload never persists a deployment",
  );

  const broken = gzipSync(Buffer.from("this is not a tar archive"));
  const accepted = await upload(projectA, "worker-function", "function", { filename: "broken.tar.gz", bytes: broken });
  assert.equal(accepted.status, 202);
  const pending = await accepted.json();
  assert.equal(pending.status, "waiting");
  assert.equal(pending.resourceId, "worker-function");
  const built = await waitFor(
    "native build failure",
    async () => (await api(projectA, "GET", `/functions/worker-function/deployments/${pending.$id}`)).body,
    (deployment) => ["failed", "ready"].includes(deployment.status),
    45_000,
  );
  assert.equal(built.status, "failed");
  assert.match(built.buildLogs, /Invalid tar\.gz deployment archive/);
  assert.ok(built.buildDuration >= 0);
  assert.equal((await api(projectA, "GET", "/functions/worker-function")).body.deploymentId, "worker-active");
  passed("build_failure_logs");

  // --- Build cancellation and build log trailer -------------------------------------------
  await seedDeployment(projectA, "function", "worker-function", "1", "build-pending", "3", {
    status: "building",
    bundle: false,
    document: { buildLogs: "Installing dependencies...\n" },
  });
  await db
    .prepare("UPDATE platform_compute_deployments SET build_started_at_ms=? WHERE (project_id,id)=(?,?)")
    .bind(Date.now() - 5_000, projectA, "build-pending")
    .run();
  const cancel = await api(projectA, "PATCH", "/functions/worker-function/deployments/build-pending/status");
  assert.equal(cancel.body.status, "canceled");
  assert.match(cancel.body.buildLogs, /Installing dependencies\.\.\./);
  assert.match(cancel.body.buildLogs, /Build has been canceled\./);
  assert.ok(cancel.body.buildDuration >= 0);
  const cancelledRow = await db
    .prepare("SELECT status,build_ended_at_ms FROM platform_compute_deployments WHERE (project_id,id)=(?,?)")
    .bind(projectA, "build-pending")
    .first();
  assert.equal(cancelledRow.status, "canceled");
  assert.ok(cancelledRow.build_ended_at_ms > 0);
  // The reference only refuses ready or failed builds; canceling a canceled build stays 200.
  const recancel = await api(projectA, "PATCH", "/functions/worker-function/deployments/build-pending/status");
  assert.equal(recancel.body.status, "canceled");
  passed("build_cancel_logs");

  // --- Function and site template catalogs ------------------------------------------------
  const functionTemplates = await api(projectA, "GET", "/functions/templates");
  assert.equal(functionTemplates.response.status, 200);
  assert.equal(typeof functionTemplates.body.total, "number");
  assert.ok(functionTemplates.body.total >= 40);
  const starter = functionTemplates.body.templates.find((template) => template.id === "starter");
  assert.ok(starter, "the starter function template is listed");
  assert.deepEqual(Object.keys(starter), [
    "icon", "id", "name", "tagline", "permissions", "events", "cron", "timeout", "useCases",
    "runtimes", "instructions", "vcsProvider", "providerRepositoryId", "providerOwner",
    "providerVersion", "variables", "scopes",
  ]);
  assert.equal(starter.runtimes.length, 1, "the installed allowlist keeps node-22 only");
  assert.deepEqual(Object.keys(starter.runtimes[0]), ["name", "commands", "entrypoint", "providerRootDirectory"]);
  assert.equal(starter.runtimes[0].name, "node-22");
  assert.equal(starter.runtimes[0].providerRootDirectory, "node/starter");
  const filteredTemplates = await api(projectA, "GET", "/functions/templates?runtimes%5B%5D=node-22&limit=10");
  assert.equal(filteredTemplates.response.status, 200);
  assert.ok(filteredTemplates.body.templates.length > 0 && filteredTemplates.body.templates.length <= 10);
  assert.ok(
    filteredTemplates.body.templates.every((template) =>
      template.runtimes.some((runtime) => runtime.name === "node-22"),
    ),
  );
  const withoutTotal = await api(projectA, "GET", "/functions/templates?total=false");
  assert.equal(withoutTotal.body.total, 0);
  await api(projectA, "GET", "/functions/templates?runtimes%5B%5D=inconnu", { status: 400 });
  const starterById = await api(projectA, "GET", "/functions/templates/starter");
  assert.equal(starterById.body.id, "starter");
  assert.equal(starterById.body.permissions[0], "any");
  assert.equal(
    (await api(projectA, "GET", "/functions/templates/inconnu", { status: 404 })).body.type,
    "function_template_not_found",
  );
  // The reference labels templates `public`; any project API key may read them.
  const publicTemplates = await runtime.dispatchFetch("http://127.0.0.1/v1/functions/templates", {
    headers: { "x-appwrite-project": projectA, "x-appwrite-key": key },
  });
  assert.equal(publicTemplates.status, 200);
  const siteTemplates = await api(projectA, "GET", "/sites/templates");
  assert.equal(siteTemplates.response.status, 200);
  const documentation = siteTemplates.body.templates.find((template) => template.key === "template-for-documentation");
  assert.ok(documentation, "the documentation site template is listed");
  assert.deepEqual(Object.keys(documentation), [
    "key", "name", "tagline", "screenshotDark", "screenshotLight", "useCases", "frameworks",
    "vcsProvider", "providerRepositoryId", "providerOwner", "providerVersion", "variables", "scopes",
  ]);
  assert.ok(documentation.screenshotDark.startsWith("http://127.0.0.1/images/sites/templates/"));
  assert.deepEqual(Object.keys(documentation.frameworks[0]), [
    "key", "name", "installCommand", "buildCommand", "outputDirectory", "providerRootDirectory",
    "buildRuntime", "adapter", "fallbackFile",
  ]);
  const siteByKey = await api(projectA, "GET", "/sites/templates/template-for-documentation");
  assert.equal(siteByKey.body.key, "template-for-documentation");
  assert.equal(
    (await api(projectA, "GET", "/sites/templates/inconnu", { status: 404 })).body.type,
    "site_template_not_found",
  );
  passed("template_catalogs");

  // --- Template deployment fetches, normalizes and builds through the pipeline ------------
  const templateDeployment = await api(projectA, "POST", "/functions/worker-function/deployments/template", {
    status: 202,
    json: {
      repository: "templates",
      owner: "acme",
      rootDirectory: "app",
      type: "branch",
      reference: "main",
      activate: false,
    },
  });
  assert.equal(templateDeployment.body.status, "waiting");
  assert.equal(templateDeployment.body.type, "vcs");
  assert.equal(templateDeployment.body.providerRepositoryName, "templates");
  assert.equal(templateDeployment.body.providerRepositoryOwner, "acme");
  assert.equal(templateDeployment.body.providerBranch, "main");
  assert.equal(templateDeployment.body.providerRootDirectory, "app");
  assert.ok(templateDeployment.body.sourceSize > 0);
  const templateBuilt = await waitFor(
    "template deployment build",
    async () => (await api(projectA, "GET", `/functions/worker-function/deployments/${templateDeployment.body.$id}`)).body,
    (deployment) => ["ready", "failed"].includes(deployment.status),
    45_000,
  );
  assert.equal(templateBuilt.status, "ready");
  assert.match(templateBuilt.buildLogs, /Native Cloudflare build completed\./);
  const templateBundle = await db
    .prepare("SELECT digest,byte_length FROM platform_compute_worker_bundles WHERE (project_id,deployment_id)=(?,?)")
    .bind(projectA, templateDeployment.body.$id)
    .first();
  assert.ok(templateBundle && templateBundle.byte_length > 0, "the template build published a Worker bundle");
  assert.equal((await api(projectA, "GET", "/functions/worker-function")).body.deploymentId, "worker-active");
  await api(projectA, "POST", "/functions/worker-function/deployments/template", {
    status: 400,
    json: { repository: "templates", owner: "acme", rootDirectory: "app", type: "branch", reference: "missing" },
  });
  passed("template_deployment_build");

  // --- VCS deployment without a linked installation is rejected like the reference --------
  const vcs = await api(projectA, "POST", "/functions/worker-function/deployments/vcs", {
    status: 404,
    json: { type: "branch", reference: "main" },
  });
  assert.equal(vcs.body.type, "installation_not_found");
  passed("vcs_deployment_requires_installation");

  // --- One archive path per VCS provider ------------------------------------------------
  for (const [resource, repository, owner] of [
    ["vcs-github", "widgets", "acme"],
    ["vcs-gitlab", "gl-repo", "acme"],
    ["vcs-gitea", "gt-repo", "acme"],
    ["vcs-bitbucket", "bb-repo", "acme"],
  ]) {
    const created = await api(projectA, "POST", `/functions/${resource}/deployments/vcs`, {
      status: 202,
      json: { type: "branch", reference: "main" },
    });
    assert.equal(created.body.type, "vcs");
    assert.equal(created.body.providerRepositoryName, repository);
    assert.equal(created.body.providerRepositoryOwner, owner);
    assert.equal(created.body.providerBranch, "main");
    const built = await waitFor(
      `${resource} deployment build`,
      async () => (await api(projectA, "GET", `/functions/${resource}/deployments/${created.body.$id}`)).body,
      (deployment) => ["ready", "failed"].includes(deployment.status),
      45_000,
    );
    assert.equal(built.status, "ready", resource + ": " + built.buildLogs);
    assert.match(built.buildLogs, /Native Cloudflare build completed\./);
    const bundle = await db
      .prepare("SELECT digest FROM platform_compute_worker_bundles WHERE (project_id,deployment_id)=(?,?)")
      .bind(projectA, created.body.$id)
      .first();
    assert.ok(bundle, resource + " published a Worker bundle");
  }
  for (const [resource, name] of [
    ["vcs-entire", "Entire"],
    ["vcs-origin", "Origin"],
  ]) {
    const unsupported = await api(projectA, "POST", `/functions/${resource}/deployments/vcs`, {
      status: 500,
      json: { type: "branch", reference: "main" },
    });
    assert.equal(unsupported.body.type, "general_server_error");
    assert.match(unsupported.body.message, new RegExp(`not supported by ${name}$`));
  }
  passed("vcs_provider_archives");

  // --- Build lease heartbeat, fencing and late completion --------------------------------
  const leaseRow = (deployment) => db
    .prepare("SELECT lease,lease_until_ms,attempts FROM platform_compute_build_intents WHERE (project_id,deployment_id)=(?,?)")
    .bind(projectA, deployment)
    .first();
  const long = await api(projectA, "POST", "/functions/worker-function/deployments/template", {
    status: 202,
    json: { repository: "templates", owner: "acme", rootDirectory: "app", type: "branch", reference: "main" },
  });
  const firstLease = await waitFor(
    "initial build lease",
    () => leaseRow(long.body.$id),
    (row) => row !== null && row.lease_until_ms > 0,
  );
  await wait(250);
  const renewedLease = await leaseRow(long.body.$id);
  assert.ok(
    renewedLease === null || renewedLease.lease_until_ms > firstLease.lease_until_ms,
    "the heartbeat renews the fixed build lease",
  );
  const longBuilt = await waitFor(
    "long build completion",
    async () => (await api(projectA, "GET", `/functions/worker-function/deployments/${long.body.$id}`)).body,
    (deployment) => ["ready", "failed"].includes(deployment.status),
    45_000,
  );
  assert.equal(longBuilt.status, "ready");
  passed("build_lease_heartbeat");

  const stolen = await api(projectA, "POST", "/functions/worker-function/deployments/template", {
    status: 202,
    json: { repository: "templates", owner: "acme", rootDirectory: "app", type: "branch", reference: "main" },
  });
  await waitFor(
    "stolen build claim",
    () => leaseRow(stolen.body.$id),
    (row) => row !== null && row.lease_until_ms > 0,
  );
  await wait(150);
  await db
    .prepare("UPDATE platform_compute_build_intents SET lease='stolen-lease',lease_until_ms=unixepoch('subsec')*1000+600000 WHERE (project_id,deployment_id)=(?,?)")
    .bind(projectA, stolen.body.$id)
    .run();
  await wait(1200);
  const stillBuilding = await api(projectA, "GET", `/functions/worker-function/deployments/${stolen.body.$id}`);
  assert.equal(stillBuilding.body.status, "building", "the fenced completion cannot write after a stolen lease");
  assert.equal((await leaseRow(stolen.body.$id)).attempts, 1);
  const sequence = await db
    .prepare("SELECT source_sequence FROM platform_compute_deployments WHERE (project_id,id)=(?,?)")
    .bind(projectA, stolen.body.$id)
    .first();
  await db
    .prepare("UPDATE platform_compute_build_intents SET lease_until_ms=0 WHERE (project_id,deployment_id)=(?,?)")
    .bind(projectA, stolen.body.$id)
    .run();
  await queue.send({
    id: "",
    build: {
      project_id: projectA,
      deployment_id: stolen.body.$id,
      deployment_sequence: sequence.source_sequence,
    },
  });
  const recovered = await waitFor(
    "stolen lease recovery",
    async () => (await api(projectA, "GET", `/functions/worker-function/deployments/${stolen.body.$id}`)).body,
    (deployment) => ["ready", "failed"].includes(deployment.status),
    45_000,
  );
  assert.equal(recovered.status, "ready");
  assert.match(recovered.buildLogs, /Native Cloudflare build completed\./);
  const updates = await db
    .prepare("SELECT count(*) AS total FROM platform_outbox WHERE event=?")
    .bind(`functions.worker-function.deployments.${stolen.body.$id}.update`)
    .first();
  assert.equal(updates.total, 1, "only the live lease publishes the deployment update");
  passed("build_lease_fences_stolen_and_late_completion");

  // --- Jobs-service callback authentication ----------------------------------------------
  const eventBody = JSON.stringify({
    id: "event-1",
    type: "open-runtimes.job.log",
    data: { meta: { projectId: projectA, deploymentId: templateDeployment.body.$id } },
  });
  const unsigned = await runtime.dispatchFetch("http://127.0.0.1/v1/jobs/event", {
    method: "POST",
    headers: { "x-appwrite-project": projectA, "x-appwrite-key": key, "content-type": "application/json" },
    body: eventBody,
  });
  assert.equal(unsigned.status, 401);
  assert.equal((await unsigned.json()).type, "user_unauthorized");
  const signed = await runtime.dispatchFetch("http://127.0.0.1/v1/jobs/event", {
    method: "POST",
    headers: {
      "x-appwrite-project": projectA,
      "x-appwrite-key": key,
      "content-type": "application/json",
      "x-signature-256": jobsSignature(eventBody),
    },
    body: eventBody,
  });
  assert.equal(signed.status, 204);
  const wrong = await runtime.dispatchFetch("http://127.0.0.1/v1/jobs/event", {
    method: "POST",
    headers: {
      "x-appwrite-project": projectA,
      "x-appwrite-key": key,
      "content-type": "application/json",
      "x-signature-256": jobsSignature("other"),
    },
    body: eventBody,
  });
  assert.equal(wrong.status, 401);
  passed("jobs_event_signature");

  assert.equal(outboundRequests, 0, "the proof never left the local API");
  process.stdout.write(
    JSON.stringify({
      suite: "compute-execution-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}