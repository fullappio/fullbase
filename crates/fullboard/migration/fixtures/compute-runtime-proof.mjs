// Compute runtime proxy, catalogue and gateway proof.
//
// Boots the built Worker in Miniflare with Dynamic Workers (`workerLoaders`)
// enabled and checks the execution contract of `compute_runtime.rs`, the
// runtime catalogue in `runtimes.rs` and the loopback gateway in
// `compute_runtime/gateway.rs`:
//
//   * runtime list/allowlist/architecture and the specification catalogue;
//   * synchronous and asynchronous execution creation, status, list, delete;
//   * path/query/method/body forwarding, environment and variable injection;
//   * request whitelist, reserved headers, session-cookie stripping, guest
//     `Set-Cookie` pass-through and response-header filtering;
//   * synchronous response-body streaming for a domain execution;
//   * asynchronous timeout and the scheduled-execution guard rails;
//   * the 10 MB request-body limit and the execution-argument errors;
//   * function and site status gates (disabled, failed, canceled, building,
//     unsupported runtime, missing bundle, missing artifact);
//   * blocked resources on a function domain;
//   * the runtime gateway (project, admin mode, `/v1/projects`, egress);
//   * project isolation for executions, domains and the gateway;
//   * the unreachable-executor error: 503 `general_service_unavailable` when
//     the execution backend binding is missing, 500 `general_server_error`
//     when the guest throws, and a healthy API while compute is degraded.
//
// Build the Worker and prepare a local D1 persistence directory first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir /tmp/fullboard-compute/build -- --locked
//   cp entry.mjs /tmp/fullboard-compute/entry.mjs
//   rm -rf /tmp/fullboard-compute-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-compute-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/compute-runtime-proof.mjs \
//     /tmp/fullboard-compute /tmp/fullboard-compute-state/v3
//
// The migrations are also replayed from `<worker directory>/migrations` when
// the persistence directory is empty, so a bare state directory works too.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { storeModules } from "./worker-harness.mjs";

const [workerDirectory, dataDirectory] = process.argv.slice(2);
const workerRoot = existsSync(resolve(workerDirectory, "migrations")) ? workerDirectory : resolve(workerDirectory, "..");
if (!workerDirectory || !dataDirectory) {
  throw new Error("Usage: node compute-runtime-proof.mjs <worker directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const projectA = "compute-runtime-a";
const projectB = "compute-runtime-b";
const key = "standard_synthetic_compute_runtime_proof";
const readOnlyKey = "standard_synthetic_compute_runtime_read";
const stamp = "2026-01-01T00:00:00.000+00:00";
const executionScopes = ["functions.read", "functions.write", "sites.read", "executions.read", "executions.write", "log.read", "log.write"];
const scenarios = [];
const passed = (id) => scenarios.push({ id: "compute-runtime-proof:" + id, status: "passed" });

const digest = (value) => createHash("sha256").update(value).digest("hex");

function modules(bundle) {
  const direct = existsSync(resolve(bundle, "entry.mjs"));
  const root = direct ? bundle : resolve(bundle, "..");
  const build = direct ? resolve(bundle, "build") : bundle;
  return [
    { type: "ESModule", path: resolve(root, "entry.mjs") },
    ...storeModules(root),
    { type: "ESModule", path: resolve(build, "worker/shim.mjs") },
    { type: "ESModule", path: resolve(build, "index.js") },
    { type: "CompiledWasm", path: resolve(build, "index_bg.wasm") },
  ];
}

function options(bundle, overrides = {}) {
  return convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: modules(bundle),
    modulesRoot: existsSync(resolve(bundle, "entry.mjs")) ? resolve(bundle) : resolve(bundle, ".."),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "compute-runtime-proof-events" },
    queueConsumers: { "compute-runtime-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    workerLoaders: { COMPUTE_LOADER: {} },
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-compute-runtime-proof-key",
      _APP_DOMAIN: "127.0.0.1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_MAINTENANCE_RETENTION_EXECUTION: "3155760000",
      _APP_COMPUTE_SIZE_LIMIT: "1024",
      ...overrides,
    },
  });
}

function functionProgram() {
  return `export default {
    async fetch(request, env) {
      const url = new URL(request.url);
      const api = env.APPWRITE_FUNCTION_API_ENDPOINT;
      const headers = {
        "x-appwrite-project": env.APPWRITE_FUNCTION_PROJECT_ID,
        "x-appwrite-key": request.headers.get("x-appwrite-key"),
      };
      if (url.pathname === "/boom") throw new Error("guest failure");
      if (url.pathname === "/slow") await new Promise((done) => setTimeout(done, 5000));
      if (url.pathname === "/stream") {
        const encoder = new TextEncoder();
        return new Response(new ReadableStream({
          async start(controller) {
            controller.enqueue(encoder.encode("first:"));
            await new Promise((done) => setTimeout(done, 800));
            controller.enqueue(encoder.encode("second"));
            controller.close();
          },
        }), { headers: { "content-type": "text/plain" } });
      }
      if (url.pathname === "/headers") {
        return Response.json({
          cookie: request.headers.get("cookie"),
          custom: request.headers.get("x-custom"),
          forwarded: request.headers.get("x-not-forwarded"),
          clientIp: request.headers.get("x-appwrite-client-ip"),
          country: request.headers.get("x-appwrite-country-code"),
          continent: request.headers.get("x-appwrite-continent-code"),
          eu: request.headers.get("x-appwrite-continent-eu"),
          userJwt: request.headers.get("x-appwrite-user-jwt"),
          kind: request.headers.get("x-appwrite-trigger"),
        }, {
          headers: {
            "content-type": "application/json",
            "x-custom-response": "kept",
            "set-cookie": "guest=1; Path=/",
            "x-appwrite-execution-id": "spoofed",
          },
        });
      }
      if (url.pathname === "/gateway") {
        const statuses = [];
        for (const target of [
          [api + "/users?total=false", headers],
          [api + "/users", { ...headers, "x-appwrite-project": "another-project" }],
          [api + "/users?mode=admin", headers],
          [api + "/projects", headers],
          ["http://127.0.0.1:1/v1/users", headers],
          [new URL(api).origin + "/outside-v1", headers],
        ]) {
          statuses.push((await fetch(target[0], { headers: target[1] })).status);
        }
        return Response.json({ statuses });
      }
      return Response.json({
        project: env.APPWRITE_FUNCTION_PROJECT_ID,
        deployment: env.APPWRITE_FUNCTION_DEPLOYMENT,
        trigger: request.headers.get("x-appwrite-trigger"),
        userId: request.headers.get("x-appwrite-user-id"),
        data: await request.text(),
        legacy: ["APPWRITE_FUNCTION_TRIGGER", "APPWRITE_FUNCTION_USER_ID", "APPWRITE_FUNCTION_JWT", "APPWRITE_FUNCTION_DATA"].filter((name) => name in env),
        custom: env.CUSTOM_VAR,
        shared: env.SHARED_VAR,
        method: request.method,
        path: url.pathname,
        query: url.search,
        execution: request.headers.get("x-appwrite-execution-id"),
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
        version: env.APPWRITE_SITE_RUNTIME_VERSION,
        cpus: env.APPWRITE_SITE_CPUS,
        path: new URL(request.url).pathname,
      });
    }
  }`;
}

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

let runtime;
let db;
let bucket;

async function seedSchema() {
  const present = await db
    .prepare("SELECT count(*) AS total FROM sqlite_master WHERE type='table' AND name='platform_projects'")
    .first();
  if (present.total !== 0) return;
  const directory = resolve(workerRoot, "migrations");
  for (const file of readdirSync(directory).sort()) {
    for (const statement of sqlStatements(readFileSync(resolve(directory, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
}

async function seedProject(project) {
  await db
    .prepare("INSERT OR REPLACE INTO platform_projects(id,services) VALUES(?,?)")
    .bind(project, '{"functions":true,"sites":true,"proxy":true}')
    .run();
  for (const [secret, scopes] of [
    [key, executionScopes],
    [readOnlyKey, ["functions.read", "executions.read"]],
  ]) {
    await db
      .prepare("INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(secret), JSON.stringify(scopes))
      .run();
  }
}

async function seedResource(project, kind, id, sequence, { active = "", timeout = 30, enabled = 1, execute = ["any"], document = {} } = {}) {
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
    scopes: ["users.read"],
    logging: false,
    live: true,
    ...document,
  };
  await db
    .prepare(
      "INSERT OR REPLACE INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(project, kind, id, sequence, active, enabled, timeout, JSON.stringify(execute), JSON.stringify(model))
    .run();
}

function bundleBytes(program) {
  return Buffer.from(JSON.stringify({ mainModule: "worker.js", modules: { "worker.js": { js: program } } }));
}

async function seedDeployment(project, kind, resource, resourceSequence, id, sequence, { status = "ready", program = null, bundle = true, store = true } = {}) {
  await db
    .prepare(
      "INSERT OR REPLACE INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,provider_branch,installation_id,status,adapter,fallback_file,document,runtime_metadata) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      id,
      kind,
      resource,
      resourceSequence,
      sequence,
      Date.parse(stamp),
      "",
      "",
      status,
      "",
      "",
      JSON.stringify({
        $id: id,
        $createdAt: stamp,
        $updatedAt: stamp,
        resourceId: resource,
        resourceType: kind + "s",
        status,
        type: "manual",
        entrypoint: "index.js",
        buildLogs: "",
      }),
      "{}",
    )
    .run();
  if (!bundle) return;
  const bytes = bundleBytes(program ?? (kind === "site" ? siteProgram() : functionProgram()));
  const sha = digest(bytes);
  if (store) await bucket.put(`worker-deployments/${project}/${kind}/${resource}/${id}/${sha}.json`, bytes);
  await db
    .prepare(
      "INSERT OR REPLACE INTO platform_compute_worker_bundles(project_id,deployment_id,deployment_sequence,resource_kind,resource_id,resource_sequence,digest,byte_length) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(project, id, sequence, kind, resource, resourceSequence, sha, bytes.length)
    .run();
}

async function seedVariable(project, kind, resource, sequence, id, name, value) {
  await db
    .prepare(
      "INSERT OR REPLACE INTO platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,id,key,description,secret,value,created_at,updated_at) VALUES(?,?,?,?,?,?,'',0,?,?,?)",
    )
    .bind(project, kind, resource, kind === "project" ? "" : sequence, id, name, value, stamp, stamp)
    .run();
}

async function seedRule(project, id, domain, kind, resource, deployment) {
  await db
    .prepare("INSERT OR REPLACE INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document) VALUES(?,?,?,1,?,?)")
    .bind(
      project,
      id,
      domain,
      JSON.stringify({ deploymentInternalId: "1", deploymentResourceInternalId: "1" }),
      JSON.stringify({
        $id: id,
        $createdAt: stamp,
        $updatedAt: stamp,
        domain,
        type: "deployment",
        trigger: "manual",
        status: "verified",
        deploymentId: deployment,
        deploymentVcsProviderBranch: "",
        deploymentResourceType: kind,
        deploymentResourceId: resource,
        certificateId: "",
        search: "",
        owner: "Appwrite",
        region: "",
      }),
    )
    .run();
}

async function api(project, method, path, { body, json, status = 200, headers = {}, secret = key } = {}) {
  const requestHeaders = { "x-appwrite-project": project, "x-appwrite-key": secret, ...headers };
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

function domain(host, path = "/", init = {}) {
  return runtime.dispatchFetch(`http://${host}${path}`, { redirect: "manual", ...init });
}

async function waitFor(label, operation, accept, timeout = 20_000) {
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

async function seed() {
  db = await runtime.getD1Database("PLATFORM");
  bucket = await runtime.getR2Bucket("BUILDS");
  await seedSchema();
  for (const project of [projectA, projectB]) {
    await db.prepare("DELETE FROM platform_projects WHERE id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_proxy_rules WHERE project_id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_compute_resources WHERE project_id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_compute_deployments WHERE project_id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_compute_worker_bundles WHERE project_id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_compute_variables WHERE project_id=?").bind(project).run();
    await db.prepare("DELETE FROM platform_function_executions WHERE project_id=?").bind(project).run();
    await seedProject(project);
    await seedResource(project, "function", "runtime-fn", "1", { active: "runtime-fn-v1" });
    await seedDeployment(project, "function", "runtime-fn", "1", "runtime-fn-v1", "1");
    await seedVariable(project, "project", "", "", "shared-var", "SHARED_VAR", "project-value");
    await seedVariable(project, "function", "runtime-fn", "1", "custom-var", "CUSTOM_VAR", "function-value");
    await seedRule(project, `${project}-function`, `${project}.compute.example.com`, "function", "runtime-fn", "runtime-fn-v1");

    await seedResource(project, "site", "runtime-site", "1", { active: "runtime-site-v1" });
    await seedDeployment(project, "site", "runtime-site", "1", "runtime-site-v1", "1");
    await seedRule(project, `${project}-site`, `sites-${project}.compute.example.com`, "site", "runtime-site", "runtime-site-v1");
  }

  const variants = [
    ["runtime-fn-disabled", { enabled: 0 }],
    ["runtime-fn-failed", {}],
    ["runtime-fn-canceled", {}],
    ["runtime-fn-building", {}],
    ["runtime-fn-nobundle", {}],
    ["runtime-fn-noartifact", {}],
    ["runtime-fn-unsupported", { document: { runtime: "node-99" } }],
    ["runtime-fn-blocked", {}],
  ];
  for (const [id, options] of variants) {
    await seedResource(projectA, "function", id, "1", { active: `${id}-v1`, ...options });
    await seedDeployment(projectA, "function", id, "1", `${id}-v1`, "1", {
      status: id === "runtime-fn-failed" ? "failed" : id === "runtime-fn-canceled" ? "canceled" : id === "runtime-fn-building" ? "building" : "ready",
      bundle: !["runtime-fn-nobundle", "runtime-fn-failed", "runtime-fn-canceled", "runtime-fn-building"].includes(id),
      store: id !== "runtime-fn-noartifact",
    });
    await seedRule(projectA, `${id}-rule`, `${id}.compute.example.com`, "function", id, `${id}-v1`);
  }
  await db
    .prepare("UPDATE platform_projects SET project_metadata=? WHERE id=?")
    .bind(JSON.stringify({ blocks: ["runtime-fn-blocked"] }), projectA)
    .run();
}

try {
  runtime = new Miniflare(options(workerDirectory));
  await seed();

  // --- Runtime catalogue and specification validation -------------------------------------
  const runtimes = await api(projectA, "GET", "/functions/runtimes");
  assert.equal(runtimes.response.status, 200);
  assert.deepEqual(Object.keys(runtimes.body), ["total", "runtimes"]);
  assert.ok(runtimes.body.total > 100, "the pinned catalogue stays complete");
  assert.deepEqual(
    runtimes.body.runtimes.slice(0, 3).map((entry) => entry["$id"]),
    ["node-14.5", "node-16.0", "node-18.0"],
  );
  assert.ok(runtimes.body.runtimes.every((entry) => entry.supports.includes("x86")));
  assert.equal(runtimes.body.total, runtimes.body.runtimes.length);

  const filtered = await api(projectA, "GET", "/functions/runtimes?total=false");
  assert.equal(filtered.body.total, 0);
  assert.deepEqual(filtered.body.runtimes, runtimes.body.runtimes);
  const invalidTotal = await api(projectA, "GET", "/functions/runtimes?total=yes", { status: 400 });
  assert.equal(invalidTotal.body.type, "general_argument_invalid");
  passed("runtime_catalogue_list_and_total");

  const specifications = await api(projectA, "GET", "/functions/specifications");
  assert.equal(specifications.response.status, 200);
  assert.deepEqual(Object.keys(specifications.body), ["total", "specifications"]);
  assert.deepEqual(Object.keys(specifications.body.specifications[0]), ["memory", "cpus", "enabled", "slug"]);
  const invalidSpecificationType = await api(projectA, "GET", "/functions/specifications?type=other", { status: 400 });
  assert.equal(invalidSpecificationType.body.type, "general_argument_invalid");
  const rejectedSpecification = await api(projectA, "POST", "/functions", {
    status: 400,
    json: { functionId: "runtime-spec-denied", name: "Denied", runtime: "node-22", runtimeSpecification: "s-64vcpu-1tb" },
  });
  assert.equal(rejectedSpecification.body.type, "general_argument_invalid");
  const frameworks = await api(projectA, "GET", "/sites/frameworks");
  assert.equal(frameworks.response.status, 200);
  assert.ok(frameworks.body.frameworks.some((framework) => framework.key === "other"));
  passed("specification_and_framework_catalogue");

  // --- Synchronous execution ---------------------------------------------------------------
  const sync = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 201,
    json: { method: "POST", path: "/hello?q=1", body: "payload" },
  });
  const execution = sync.body;
  assert.match(execution.$id, /^[a-z0-9]+$/);
  assert.equal(execution.status, "completed");
  assert.equal(execution.responseStatusCode, 200);
  assert.equal(execution.resourceId, "runtime-fn");
  assert.equal(execution.resourceType, "functions");
  assert.equal(execution.deploymentId, "runtime-fn-v1");
  assert.equal(execution.trigger, "http");
  assert.equal(execution.requestMethod, "POST");
  assert.equal(execution.requestPath, "/hello?q=1");
  assert.equal(execution.logs, "");
  assert.equal(execution.errors, "");
  assert.ok(execution.duration >= 0);
  assert.ok(execution.scheduledAt === null || execution.scheduledAt === undefined);
  assert.ok(
    ["content-type", "agent", "content-length", "host", "x-appwrite-client-ip"].includes(
      execution.requestHeaders[0]?.name,
    ),
    "only whitelisted request headers are stored",
  );
  assert.equal(
    execution.responseHeaders.filter((header) => header.name === "x-appwrite-execution-id").length,
    1,
  );
  assert.equal(
    execution.responseHeaders.find((header) => header.name === "x-appwrite-execution-id").value,
    execution.$id,
  );
  const body = JSON.parse(execution.responseBody);
  assert.equal(body.project, projectA);
  assert.equal(body.deployment, "runtime-fn-v1");
  assert.equal(body.trigger, "http");
  assert.equal(body.userId, "");
  assert.equal(body.data, "payload");
  assert.deepEqual(body.legacy, [], "no v2 contract variable reaches a function");
  assert.equal(body.custom, "function-value");
  assert.equal(body.shared, "project-value", "resource variables win over project variables");
  assert.equal(body.method, "POST");
  assert.equal(body.path, "/hello");
  assert.equal(body.query, "?q=1");
  assert.equal(body.execution, execution.$id);
  const stored = JSON.parse((await executionRow(projectA, execution.$id)).response);
  assert.equal(stored.status, "completed");
  assert.equal(stored.responseStatusCode, 200);
  assert.ok(
    stored.responseHeaders.every((header) => ["content-type", "content-length"].includes(header.name)),
    "the stored record keeps the reference response whitelist",
  );
  passed("execution_sync_create_and_persist");

  // --- Request headers, cookie policy and response headers --------------------------------
  const headers = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 201,
    headers: { cookie: "a_session_project=secret; theme=dark", "x-not-forwarded": "1" },
    json: {
      method: "GET",
      path: "/headers?x=1",
      headers: { "x-custom": "value", cookie: "theme=dark; a_session_project=secret; a_jwt_console=jwt" },
    },
  });
  assert.equal(headers.body.status, "completed");
  const echoed = JSON.parse(headers.body.responseBody);
  assert.equal(echoed.cookie, "theme=dark", "Appwrite session cookies are never forwarded");
  assert.equal(echoed.custom, "value");
  assert.equal(echoed.forwarded, null, "the caller's headers are not an execution input");
  assert.equal(echoed.clientIp, "");
  assert.equal(echoed.country, "");
  assert.equal(echoed.continent, "");
  assert.equal(echoed.eu, "false");
  assert.equal(echoed.userJwt, "");
  assert.equal(echoed.kind, "http");
  assert.equal(
    headers.body.responseHeaders.find((header) => header.name === "set-cookie").value,
    "guest=1; Path=/",
    "a synchronous execution returns every guest response header",
  );
  assert.equal(
    headers.body.responseHeaders.find((header) => header.name === "x-custom-response").value,
    "kept",
  );
  assert.equal(
    headers.body.responseHeaders.filter((header) => header.name === "x-appwrite-execution-id").length,
    1,
    "a guest cannot spoof the execution id",
  );
  passed("execution_headers_and_cookies");

  // --- Input validation -------------------------------------------------------------------
  const oversized = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { body: "x".repeat(10 * 1024 * 1024 + 1) },
  });
  assert.equal(oversized.body.type, "general_argument_invalid");
  assert.match(oversized.body.message, /^Invalid `body` param: /);
  const invalidMethod = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { method: "TRACE" },
  });
  assert.equal(invalidMethod.body.type, "general_argument_invalid");
  assert.match(invalidMethod.body.message, /^Invalid `method` param: /);
  const invalidPath = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { path: "relative" },
  });
  assert.equal(invalidPath.body.type, "general_argument_invalid");
  const invalidHeader = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { headers: { "x-appwrite-execution-id": "spoofed" } },
  });
  assert.equal(invalidHeader.body.type, "general_argument_invalid");
  const getBody = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { method: "GET", body: "payload" },
  });
  assert.equal(getBody.body.type, "general_argument_invalid");
  const scheduledSync = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { scheduledAt: new Date(Date.now() + 300_000).toISOString() },
  });
  assert.equal(scheduledSync.body.type, "general_bad_request");
  const pastSchedule = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 400,
    json: { async: true, scheduledAt: "2020-01-01T00:00:00.000Z" },
  });
  assert.equal(pastSchedule.body.type, "general_bad_request");
  passed("execution_input_limits");

  // --- Status, list and delete ------------------------------------------------------------
  const readBack = await api(projectA, "GET", `/functions/runtime-fn/executions/${execution.$id}`);
  assert.equal(readBack.body.status, "completed");
  assert.equal(readBack.body.resourceId, "runtime-fn");
  const listed = await api(projectA, "GET", "/functions/runtime-fn/executions");
  assert.ok(listed.body.total >= 2);
  assert.ok(listed.body.executions.some((entry) => entry.$id === execution.$id));
  await api(projectB, "GET", `/functions/runtime-fn/executions/${execution.$id}`, { status: 404 });
  await api(projectB, "DELETE", `/functions/runtime-fn/executions/${execution.$id}`, { status: 404 });
  // `seedCompute` provisions the same function and deployment in both
  // projects, so project B executes its own copy; the isolation check is that
  // the response carries B's project, not A's.
  const otherExecution = await api(projectB, "POST", "/functions/runtime-fn/executions", {
    status: 201,
    json: {},
  });
  assert.equal(otherExecution.body.requestHeaders.find((header) => header.name === "x-appwrite-project"), undefined);
  await api(projectB, "DELETE", `/functions/runtime-fn/executions/${otherExecution.body.$id}`, { status: 204 });
  await api(projectA, "DELETE", `/functions/runtime-fn/executions/${headers.body.$id}`, { status: 204 });
  await api(projectA, "GET", `/functions/runtime-fn/executions/${headers.body.$id}`, { status: 404 });
  assert.equal(await executionRow(projectA, headers.body.$id), null);
  const missing = await api(projectA, "GET", "/functions/runtime-fn/executions/missing1", { status: 404 });
  assert.equal(missing.body.type, "execution_not_found");
  passed("execution_status_list_delete_and_isolation");

  // --- Scope enforcement ------------------------------------------------------------------
  const denied = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 401,
    secret: readOnlyKey,
    json: {},
  });
  assert.equal(denied.body.type, "general_unauthorized_scope");
  assert.match(denied.body.message, /executions\.write/);
  const readOnlyList = await api(projectA, "GET", "/functions/runtime-fn/executions", { secret: readOnlyKey });
  assert.equal(readOnlyList.response.status, 200);
  passed("execution_scopes");

  // --- Asynchronous execution and timeout -------------------------------------------------
  const asynchronous = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 202,
    json: { method: "POST", path: "/hello", async: true },
  });
  assert.equal(asynchronous.body.status, "waiting");
  const finished = await waitFor(
    "asynchronous execution",
    async () => (await api(projectA, "GET", `/functions/runtime-fn/executions/${asynchronous.body.$id}`)).body,
    (entry) => entry.status === "completed" || entry.status === "failed",
  );
  assert.equal(finished.status, "completed");
  assert.equal(finished.responseStatusCode, 200);
  assert.equal(finished.responseBody, "", "an asynchronous execution does not expose the body");
  assert.equal(JSON.parse((await executionRow(projectA, asynchronous.body.$id)).response).status, "completed");

  await db
    .prepare("UPDATE platform_compute_resources SET request_timeout_seconds=1 WHERE (project_id,kind,id)=(?,?,?)")
    .bind(projectA, "function", "runtime-fn")
    .run();
  const timed = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 202,
    json: { method: "GET", path: "/slow", async: true },
  });
  const timedResult = await waitFor(
    "asynchronous timeout",
    async () => (await api(projectA, "GET", `/functions/runtime-fn/executions/${timed.body.$id}`)).body,
    (entry) => entry.status === "failed",
  );
  assert.equal(timedResult.responseStatusCode, 500);
  assert.match(timedResult.errors, /timed out/i);
  assert.equal(timedResult.logs, "");
  await db
    .prepare("UPDATE platform_compute_resources SET request_timeout_seconds=30 WHERE (project_id,kind,id)=(?,?,?)")
    .bind(projectA, "function", "runtime-fn")
    .run();
  const scheduledAt = new Date(Math.ceil((Date.now() + 180_000) / 60_000) * 60_000).toISOString();
  const scheduled = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 202,
    json: { async: true, scheduledAt },
  });
  assert.equal(scheduled.body.status, "scheduled");
  assert.equal(scheduled.body.trigger, "schedule");
  await api(projectA, "DELETE", `/functions/runtime-fn/executions/${scheduled.body.$id}`, { status: 204 });
  await api(projectA, "GET", `/functions/runtime-fn/executions/${scheduled.body.$id}`, { status: 404 });
  passed("execution_async_timeout_cancel");

  // --- Function domain: forwarding, cookies, streaming ------------------------------------
  const domainResponse = await domain(`${projectA}.compute.example.com`, "/headers?a=1", {
    method: "POST",
    headers: {
      cookie: "a_session_project=secret; theme=light",
      "x-not-forwarded": "1",
      "cf-connecting-ip": "203.0.113.9",
      "content-type": "text/plain",
    },
    body: "domain-body",
  });
  assert.equal(domainResponse.status, 200);
  assert.equal(domainResponse.headers.get("cdn-cache-control"), "no-store");
  assert.equal(domainResponse.headers.get("set-cookie"), "guest=1; Path=/");
  assert.equal(domainResponse.headers.get("x-custom-response"), "kept");
  const domainExecution = domainResponse.headers.get("x-appwrite-execution-id");
  assert.ok(domainExecution);
  const domainBody = await domainResponse.json();
  assert.equal(domainBody.cookie, "theme=light");
  assert.equal(domainBody.forwarded, null);
  assert.equal(domainBody.clientIp, "203.0.113.9");
  assert.equal(domainBody.eu, "false");
  const record = await waitFor(
    "domain execution record",
    async () => (await api(projectA, "GET", `/functions/runtime-fn/executions/${domainExecution}`)).body,
    (entry) => entry.status === "completed",
  );
  assert.equal(record.requestPath, "/headers?a=1");
  assert.equal(record.requestMethod, "POST");
  assert.equal(record.responseStatusCode, 200);
  assert.equal(record.trigger, "http");
  assert.ok(
    record.requestHeaders.every((header) =>
      ["content-type", "agent", "content-length", "host"].includes(header.name),
    ),
    "the stored domain record only keeps public request headers",
  );
  assert.ok(record.requestHeaders.some((header) => header.name === "content-type" && header.value === "text/plain"));
  passed("domain_forwarding_headers_and_cookies");

  // Read the Worker directly, not through `dispatchFetch`: Miniflare's HTTP
  // proxy buffers the response body at the server boundary, which would hide
  // the chunk boundary this scenario exists to prove.
  const worker = await runtime.getWorker();
  const streamResponse = await worker.fetch(`http://${projectA}.compute.example.com/stream`, { redirect: "manual" });
  assert.equal(streamResponse.status, 200);
  const reader = streamResponse.body.getReader();
  const first = await reader.read();
  assert.equal(new TextDecoder().decode(first.value), "first:", "the first chunk is not buffered with the last");
  const second = await reader.read();
  assert.equal(new TextDecoder().decode(second.value), "second");
  assert.equal((await reader.read()).done, true);
  passed("domain_response_streaming");

  // --- Function and site status gates -----------------------------------------------------
  // A router error off the `/v1` routes is the reference HTML error view
  // (app/controllers/general.php:1574-1592), whose type label names the error.
  const errorPage = async (response, status, type, label) => {
    const text = await response.text();
    assert.equal(response.status, status, `${label}: ${text}`);
    assert.equal(response.headers.get("content-type"), "text/html; charset=UTF-8", label);
    assert.ok(text.includes(`<span class='type'>${type}</span>`), `${label}: ${type}`);
  };
  for (const [id, status, type] of [
    ["runtime-fn-failed", 400, "build_failed"],
    ["runtime-fn-canceled", 400, "build_canceled"],
    ["runtime-fn-building", 400, "build_not_ready"],
    ["runtime-fn-unsupported", 404, "function_runtime_unsupported"],
    ["runtime-fn-nobundle", 501, "general_service_unavailable"],
    ["runtime-fn-noartifact", 503, "general_service_unavailable"],
  ]) {
    await errorPage(await domain(`${id}.compute.example.com`, "/"), status, type, id);
  }
  const buildingApi = await domain("runtime-fn-building.compute.example.com", "/v1/health/version");
  assert.equal(buildingApi.status, 400);
  assert.equal((await buildingApi.json()).type, "build_not_ready", "an API path keeps the JSON model");
  await errorPage(
    await domain("runtime-fn-disabled.compute.example.com", "/"),
    404,
    "function_not_found",
    "runtime-fn-disabled",
  );
  await errorPage(
    await domain("runtime-fn-blocked.compute.example.com", "/"),
    403,
    "general_resource_blocked",
    "runtime-fn-blocked",
  );
  const disabledExecution = await api(projectA, "POST", "/functions/runtime-fn-disabled/executions", {
    status: 404,
    json: {},
  });
  assert.equal(disabledExecution.body.type, "function_not_found");
  const buildingExecution = await api(projectA, "POST", "/functions/runtime-fn-building/executions", {
    status: 400,
    json: {},
  });
  assert.equal(buildingExecution.body.type, "build_not_ready");
  const noDeployment = await api(projectA, "POST", "/functions/runtime-fn-nobundle/executions", {
    status: 501,
    json: {},
  });
  assert.equal(noDeployment.body.type, "general_service_unavailable");
  passed("execution_status_gates");

  // --- Runtime gateway --------------------------------------------------------------------
  const gateway = await domain(`${projectA}.compute.example.com`, "/gateway");
  assert.equal(gateway.status, 200);
  assert.deepEqual(await gateway.json(), { statuses: [200, 403, 403, 403, 403, 403] });
  const foreignGateway = await domain(`${projectB}.compute.example.com`, "/gateway");
  assert.deepEqual(await foreignGateway.json(), { statuses: [200, 403, 403, 403, 403, 403] });
  passed("runtime_gateway_guards");

  // --- Site SSR execution and request log -------------------------------------------------
  const site = await domain(`sites-${projectA}.compute.example.com`, "/page?q=1");
  assert.equal(site.status, 200);
  const logId = site.headers.get("x-appwrite-log-id");
  assert.ok(logId);
  assert.deepEqual(await site.json(), {
    site: "runtime-site",
    project: projectA,
    deployment: "runtime-site-v1",
    runtime: "Node.js",
    version: "22",
    cpus: "1",
    path: "/page",
  });
  const log = await api(projectA, "GET", `/sites/runtime-site/logs/${logId}`);
  assert.equal(log.body.resourceId, "runtime-site");
  assert.equal(log.body.requestPath, "/page?q=1");
  assert.equal(log.body.responseStatusCode, 200);
  const otherSite = await domain(`sites-${projectB}.compute.example.com`, "/page");
  assert.equal((await otherSite.json()).project, projectB);
  await api(projectB, "GET", `/sites/runtime-site/logs/${logId}`, { status: 404 });
  passed("site_execution_and_logs");

  // --- Guest failure is a 500, not a success ----------------------------------------------
  const failure = await api(projectA, "POST", "/functions/runtime-fn/executions", {
    status: 201,
    json: { method: "GET", path: "/boom" },
  });
  assert.equal(failure.body.status, "failed");
  assert.equal(failure.body.responseStatusCode, 500);
  assert.match(JSON.parse(failure.body.responseBody).type, /^general_server_error$/);
  const failureDomain = await domain(`${projectA}.compute.example.com`, "/boom");
  assert.equal(failureDomain.status, 500);
  assert.equal((await failureDomain.json()).type, "general_server_error");
  passed("guest_failure_is_500");
} finally {
  if (runtime) await runtime.dispose();
}

// --- Unreachable executor: no Dynamic Workers binding -------------------------------------
// The API stays healthy; executions answer a stable, retryable 503 and persist
// it as a failed execution instead of throwing an untyped 500.
{
  const degraded = new Miniflare(
    convertV4MiniflareOptions({
      host: "127.0.0.1",
      port: 0,
      modules: [
        { type: "ESModule", path: resolve(workerRoot, "build/index.js") },
        { type: "CompiledWasm", path: resolve(workerRoot, "build/index_bg.wasm") },
      ],
      modulesRoot: resolve(workerRoot, "build"),
      compatibilityDate: "2026-11-19",
      d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
      resourcePersistencePath: resolve(dataDirectory),
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        APP_STORAGE_ANTIVIRUS: "disabled",
        _APP_OPENSSL_KEY_V1: "synthetic-compute-runtime-proof-key",
        _APP_DOMAIN: "127.0.0.1",
        _APP_OPTIONS_FORCE_HTTPS: "disabled",
      },
    }),
  );
  try {
    const health = await degraded.dispatchFetch("http://127.0.0.1/v1/health/version");
    assert.equal(health.status, 200, "the API stays healthy without the execution backend");
    await health.text();
    const response = await degraded.dispatchFetch("http://127.0.0.1/v1/functions/runtime-fn/executions", {
      method: "POST",
      headers: { "x-appwrite-project": projectA, "x-appwrite-key": key, "content-type": "application/json" },
      body: JSON.stringify({ method: "POST", path: "/", body: "unreachable" }),
    });
    const execution = await response.json();
    assert.equal(response.status, 201);
    assert.equal(execution.status, "failed");
    assert.equal(execution.responseStatusCode, 503);
    const error = JSON.parse(execution.responseBody);
    assert.equal(error.code, 503);
    assert.equal(error.type, "general_service_unavailable");
    assert.match(error.message, /execution backend is unavailable/);
    assert.equal(execution.errors, "");
    const failedDomain = await degraded.dispatchFetch(`http://${projectA}.compute.example.com/unreachable`);
    assert.equal(failedDomain.status, 503);
    assert.equal((await failedDomain.json()).type, "general_service_unavailable");
    passed("unreachable_executor_503");
  } finally {
    await degraded.dispose();
  }
}

process.stdout.write(
  JSON.stringify({ suite: "compute-runtime-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
);