// Compute model, specification and deployment-status proof.
//
// Exercises the shared contract in `crates/fullboard/compute_models.rs`
// through the public routes and the rows those routes read:
//
//   * `/v1/{functions,sites}/specifications` shape, order and plan limits;
//   * function/site create defaults with and without a plan specification list;
//   * valid and invalid `buildSpecification` / `runtimeSpecification` values;
//   * every field bound the compute writes enforce (name, description,
//     entrypoint, commands, scopes, timeout, retention, intervals, arrays);
//   * runtime and framework allowlists (catalog support vs `_APP_*_RUNTIMES`);
//   * the exact `function`, `site`, `deployment` and `variable` response models,
//     including model defaults, `$id`/`$createdAt`/`$updatedAt` and the absence
//     of `$permissions`/`$sequence`;
//   * variable secret masking and the function/site `vars` sub-model;
//   * every deployment status and the waiting/processing/building ->
//     ready/failed or canceled transition, including idempotent cancel and
//     `build_already_completed`.
//
// Usage, after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/compute-models-proof.mjs \
//     crates/fullboard/worker /tmp/fullboard-compute-models-state

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync, mkdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { storeModules } from "./worker-harness.mjs";

const [workerDirectory, dataDirectory] = process.argv.slice(2);
if (!workerDirectory || !dataDirectory) {
  throw new Error(
    "Usage: node compute-models-proof.mjs <worker directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "compute-models-proof";
const planProject = "compute-models-proof-plan";
const key = "standard_synthetic_compute_models_proof";
const stamp = "2026-01-01T00:00:00.000+00:00";
const isoPattern = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}\+00:00$/;
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "compute-models-proof:" + scenario, status: "passed" });

const FUNCTION_FIELDS = [
  "$id",
  "$createdAt",
  "$updatedAt",
  "execute",
  "name",
  "description",
  "enabled",
  "live",
  "logging",
  "runtime",
  "deploymentRetention",
  "deploymentId",
  "deploymentCreatedAt",
  "latestDeploymentId",
  "latestDeploymentCreatedAt",
  "latestDeploymentStatus",
  "scopes",
  "vars",
  "events",
  "schedule",
  "interval",
  "timeout",
  "entrypoint",
  "commands",
  "version",
  "installationId",
  "providerRepositoryId",
  "providerBranch",
  "providerRootDirectory",
  "providerSilentMode",
  "providerComments",
  "providerDeployments",
  "providerStatuses",
  "providerBranches",
  "providerPaths",
  "buildSpecification",
  "runtimeSpecification",
];
const SITE_FIELDS = [
  "$id",
  "$createdAt",
  "$updatedAt",
  "name",
  "description",
  "enabled",
  "live",
  "logging",
  "framework",
  "deploymentRetention",
  "deploymentId",
  "deploymentCreatedAt",
  "deploymentScreenshotLight",
  "deploymentScreenshotDark",
  "latestDeploymentId",
  "latestDeploymentCreatedAt",
  "latestDeploymentStatus",
  "scopes",
  "vars",
  "timeout",
  "installCommand",
  "buildCommand",
  "startCommand",
  "outputDirectory",
  "installationId",
  "providerRepositoryId",
  "providerBranch",
  "providerRootDirectory",
  "providerSilentMode",
  "providerComments",
  "providerDeployments",
  "providerStatuses",
  "providerBranches",
  "providerPaths",
  "buildSpecification",
  "runtimeSpecification",
  "buildRuntime",
  "adapter",
  "fallbackFile",
];
const DEPLOYMENT_FIELDS = [
  "$id",
  "$createdAt",
  "$updatedAt",
  "type",
  "resourceId",
  "resourceType",
  "entrypoint",
  "sourceSize",
  "buildSize",
  "totalSize",
  "buildId",
  "activate",
  "screenshotLight",
  "screenshotDark",
  "status",
  "buildLogs",
  "buildDuration",
  "providerRepositoryName",
  "providerRepositoryOwner",
  "providerRepositoryUrl",
  "providerCommitHash",
  "providerCommitAuthorUrl",
  "providerCommitAuthor",
  "providerCommitMessage",
  "providerCommitUrl",
  "providerBranch",
  "providerBranchUrl",
];
const VARIABLE_FIELDS = [
  "$id",
  "$createdAt",
  "$updatedAt",
  "key",
  "description",
  "value",
  "secret",
  "resourceType",
  "resourceId",
];

const SPECIFICATIONS = [
  { memory: 512, cpus: 0.5, slug: "s-0.5vcpu-512mb" },
  { memory: 512, cpus: 1, slug: "s-1vcpu-512mb" },
  { memory: 1024, cpus: 1, slug: "s-1vcpu-1gb" },
  { memory: 2048, cpus: 2, slug: "s-2vcpu-2gb" },
  { memory: 4096, cpus: 2, slug: "s-2vcpu-4gb" },
  { memory: 4096, cpus: 4, slug: "s-4vcpu-4gb" },
  { memory: 8192, cpus: 4, slug: "s-4vcpu-8gb" },
  { memory: 4096, cpus: 8, slug: "s-8vcpu-4gb" },
  { memory: 8192, cpus: 8, slug: "s-8vcpu-8gb" },
];
const ALL_SLUGS = SPECIFICATIONS.map((specification) => specification.slug);
const specificationMessage = (slugs) => "Specification must be one of: " + slugs.join(", ");
const DEPLOYMENT_STATUSES = ["waiting", "processing", "building", "ready", "canceled", "failed"];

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
    queueProducers: { EVENTS: "compute-models-proof-events" },
    queueConsumers: { "compute-models-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-compute-models-key",
      _APP_DOMAIN: "127.0.0.1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_FUNCTIONS_TIMEOUT: "900",
      _APP_SITES_TIMEOUT: "30",
      _APP_FUNCTIONS_RUNTIMES: "node-22",
      _APP_SITES_RUNTIMES: "node-22",
    },
  }),
);

const digest = (value) => createHash("sha256").update(value).digest("hex");

// D1 exec() runs one newline-separated query per line, so replay migrations
// through prepare(); depth and CASE tracking keep trigger bodies intact.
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

let db;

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

async function seedProject(id, metadata = {}) {
  await db
    .prepare("INSERT INTO platform_projects(id,services,project_metadata) VALUES(?,?,?)")
    .bind(id, '{"functions":true,"sites":true,"proxy":true}', JSON.stringify(metadata))
    .run();
  await db
    .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
    .bind(
      id,
      digest(key),
      JSON.stringify(["functions.read", "functions.write", "sites.read", "sites.write", "users.read"]),
    )
    .run();
}

async function call(projectId, method, path, { json, headers = {} } = {}) {
  const requestHeaders = { "x-appwrite-project": projectId, "x-appwrite-key": key, ...headers };
  let body;
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, {
    method,
    headers: requestHeaders,
    body,
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null, headers: response.headers };
}

async function ok(projectId, method, path, options = {}, status = 200) {
  const result = await call(projectId, method, path, options);
  assert.equal(
    result.status,
    status,
    `${method} ${path} for ${projectId}: expected ${status}, got ${result.status}: ${JSON.stringify(result.body)}`,
  );
  return result.body;
}

function expectShape(body, fields, label) {
  assert.deepEqual(Object.keys(body), fields, `${label}: response fields`);
  for (const field of ["$id", "$createdAt", "$updatedAt"]) {
    assert.equal(typeof body[field], "string", `${label}: ${field} must be a string`);
  }
  assert.equal("$permissions" in body, false, `${label}: $permissions must not leak`);
  assert.equal("$sequence" in body, false, `${label}: $sequence must not leak`);
}

async function expectParameterMethod(label, projectId, method, path, payload, field, message) {
  const result = await call(projectId, method, path, { json: method === "GET" ? undefined : payload });
  assert.equal(result.status, 400, `${label}: status ${JSON.stringify(result.body)}`);
  assert.equal(result.body.type, "general_argument_invalid", `${label}: type`);
  assert.equal(result.body.message, "Invalid `" + field + "` param: " + message, `${label}: message`);
  passed(label);
}

async function expectParameter(label, projectId, path, payload, field, message) {
  await expectParameterMethod(label, projectId, "POST", path, payload, field, message);
}

async function expectApi(label, projectId, method, path, payload, status, type, message) {
  const result = await call(projectId, method, path, { json: payload });
  assert.equal(result.status, status, `${label}: status ${JSON.stringify(result.body)}`);
  assert.equal(result.body.type, type, `${label}: type`);
  assert.equal(result.body.message, message, `${label}: message`);
  passed(label);
}

function functionPayload(functionId, overrides = {}) {
  return {
    functionId,
    name: "Proof Function",
    runtime: "node-22",
    entrypoint: "index.js",
    commands: "",
    execute: ["any"],
    ...overrides,
  };
}

function sitePayload(siteId, overrides = {}) {
  return {
    siteId,
    name: "Proof Site",
    framework: "other",
    buildRuntime: "node-22",
    ...overrides,
  };
}

async function seedResource(kind, id, sequence, { document = {}, timeout = 15, enabled = 1, execute = ["any"] } = {}) {
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(project, kind, id, sequence, "", enabled, timeout, JSON.stringify(execute), JSON.stringify(document))
    .run();
}

async function resourceSequence(kind, id) {
  const row = await db
    .prepare("SELECT source_sequence FROM platform_compute_resources WHERE project_id=? AND kind=? AND id=?")
    .bind(project, kind, id)
    .first();
  assert.ok(row, `missing ${kind} ${id}`);
  return row.source_sequence;
}

function deploymentModel(kind, resource, id, overrides = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    type: "manual",
    resourceId: resource,
    resourceType: kind + "s",
    entrypoint: "index.js",
    sourceSize: 1024,
    buildSize: 2048,
    totalSize: 3072,
    buildId: "build-" + id,
    activate: false,
    screenshotLight: "",
    screenshotDark: "",
    status: "ready",
    buildLogs: "built",
    buildDuration: 7,
    providerRepositoryName: "",
    providerRepositoryOwner: "",
    providerRepositoryUrl: "",
    providerCommitHash: "",
    providerCommitAuthorUrl: "",
    providerCommitAuthor: "",
    providerCommitMessage: "",
    providerCommitUrl: "",
    providerBranch: "",
    providerBranchUrl: "",
    ...overrides,
  };
}

async function seedDeployment(kind, resource, id, sequence, { status = "ready", document } = {}) {
  const resourceSequenceValue = await resourceSequence(kind, resource);
  const model = document === undefined ? deploymentModel(kind, resource, id, { status }) : document;
  await db
    .prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,provider_branch,installation_id,status,adapter,fallback_file,document,runtime_metadata,build_started_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(
      project,
      id,
      kind,
      resource,
      resourceSequenceValue,
      sequence,
      Date.parse(stamp),
      "",
      "",
      status,
      "",
      "",
      JSON.stringify(model),
      "{}",
      Date.parse(stamp),
    )
    .run();
}

function expectIso(value, label) {
  assert.match(value, isoPattern, `${label}: ISO 8601 timestamp`);
}

async function main() {
  rmSync(dataDirectory, { recursive: true, force: true });
  mkdirSync(dataDirectory, { recursive: true });
  db = await runtime.getD1Database("PLATFORM");
  await seedSchema();
  await seedProject(project);
  await seedProject(planProject, {
    plan: {
      runtimeSpecifications: ["s-1vcpu-1gb"],
      buildSpecifications: ["s-2vcpu-2gb"],
    },
  });

  // Model defaults are the rows a legacy/imported `{}` document exposes. They
  // prove the table even when a create path overlays a model value.
  await seedResource("function", "legacy-function", 1, { document: {}, execute: ["any"] });
  await seedResource("site", "legacy-site", 2, { document: {} });

  const legacyFunction = await ok(project, "GET", "/functions/legacy-function");
  expectShape(legacyFunction, FUNCTION_FIELDS, "legacy function");
  assert.equal(legacyFunction.$id, "legacy-function");
  assert.equal(legacyFunction.name, "");
  assert.equal(legacyFunction.runtime, "");
  assert.deepEqual(legacyFunction.execute, ["any"]);
  assert.deepEqual(legacyFunction.vars, []);
  assert.deepEqual(legacyFunction.scopes, []);
  assert.equal(legacyFunction.enabled, true);
  assert.equal(legacyFunction.live, true);
  assert.equal(legacyFunction.logging, true);
  assert.equal(legacyFunction.interval, null);
  assert.equal(legacyFunction.timeout, 15);
  assert.equal(legacyFunction.version, "v5");
  assert.equal(legacyFunction.buildSpecification, "s-1vcpu-512mb");
  assert.equal(legacyFunction.runtimeSpecification, "s-1vcpu-512mb");
  assert.equal(legacyFunction.latestDeploymentStatus, "");
  passed("function_model_defaults");

  const legacySite = await ok(project, "GET", "/sites/legacy-site");
  expectShape(legacySite, SITE_FIELDS, "legacy site");
  assert.equal(legacySite.$id, "legacy-site");
  assert.equal(legacySite.adapter, null);
  assert.equal(legacySite.fallbackFile, null);
  assert.equal(legacySite.buildRuntime, "");
  assert.equal(legacySite.timeout, 15);
  assert.equal(legacySite.buildSpecification, "s-1vcpu-512mb");
  assert.equal(legacySite.runtimeSpecification, "s-1vcpu-512mb");
  assert.deepEqual(legacySite.vars, []);
  passed("site_model_defaults");

  const functionModel = await ok(
    project,
    "POST",
    "/functions",
    {
      json: functionPayload("function-model", {
        description: "Created by the compute model proof",
        logging: false,
        timeout: 42,
        deploymentRetention: 7,
        scopes: ["users.read"],
        providerBranches: ["main"],
        providerPaths: ["src/**"],
        buildSpecification: "s-2vcpu-2gb",
        runtimeSpecification: "s-1vcpu-1gb",
      }),
    },
    201,
  );
  expectShape(functionModel, FUNCTION_FIELDS, "created function");
  assert.equal(functionModel.$id, "function-model");
  assert.equal(functionModel.name, "Proof Function");
  assert.equal(functionModel.description, "Created by the compute model proof");
  assert.equal(functionModel.runtime, "node-22");
  assert.equal(functionModel.entrypoint, "index.js");
  assert.equal(functionModel.commands, "");
  assert.equal(functionModel.logging, false);
  assert.equal(functionModel.timeout, 42);
  assert.equal(functionModel.deploymentRetention, 7);
  assert.deepEqual(functionModel.execute, ["any"]);
  assert.deepEqual(functionModel.scopes, ["users.read"]);
  assert.deepEqual(functionModel.providerBranches, ["main"]);
  assert.deepEqual(functionModel.providerPaths, ["src/**"]);
  assert.equal(functionModel.buildSpecification, "s-2vcpu-2gb");
  assert.equal(functionModel.runtimeSpecification, "s-1vcpu-1gb");
  assert.equal(functionModel.schedule, "");
  assert.equal(functionModel.interval, 0);
  assert.equal(functionModel.live, true);
  assert.equal(functionModel.version, "v5");
  assert.equal(functionModel.latestDeploymentStatus, "");
  expectIso(functionModel.$createdAt, "created function $createdAt");
  expectIso(functionModel.$updatedAt, "created function $updatedAt");
  passed("function_model_create");

  await wait(5);
  const updatedFunction = await ok(project, "PUT", "/functions/function-model", {
    json: functionPayload("function-model", {
      name: "Updated Proof Function",
      timeout: 43,
      buildSpecification: "s-1vcpu-512mb",
      runtimeSpecification: "s-2vcpu-2gb",
    }),
  });
  expectShape(updatedFunction, FUNCTION_FIELDS, "updated function");
  assert.equal(updatedFunction.name, "Updated Proof Function");
  assert.equal(updatedFunction.timeout, 43);
  assert.equal(updatedFunction.buildSpecification, "s-1vcpu-512mb");
  assert.equal(updatedFunction.runtimeSpecification, "s-2vcpu-2gb");
  assert.equal(updatedFunction.$createdAt, functionModel.$createdAt);
  assert.ok(updatedFunction.$updatedAt > functionModel.$updatedAt, "update advances $updatedAt");
  passed("function_model_update");

  const siteModel = await ok(
    project,
    "POST",
    "/sites",
    {
      json: sitePayload("site-model", {
        description: "Created by the compute model proof",
        logging: false,
        timeout: 30,
        installCommand: "npm install",
        buildCommand: "npm run build",
        startCommand: "",
        outputDirectory: "build",
        adapter: "static",
        fallbackFile: "index.html",
        scopes: ["users.read"],
        buildSpecification: "s-2vcpu-2gb",
        runtimeSpecification: "s-1vcpu-1gb",
      }),
    },
    201,
  );
  expectShape(siteModel, SITE_FIELDS, "created site");
  assert.equal(siteModel.$id, "site-model");
  assert.equal(siteModel.name, "Proof Site");
  assert.equal(siteModel.framework, "other");
  assert.equal(siteModel.buildRuntime, "node-22");
  assert.equal(siteModel.timeout, 30);
  assert.equal(siteModel.installCommand, "npm install");
  assert.equal(siteModel.buildCommand, "npm run build");
  assert.equal(siteModel.outputDirectory, "build");
  assert.equal(siteModel.adapter, "static");
  assert.equal(siteModel.fallbackFile, "index.html");
  assert.equal(siteModel.buildSpecification, "s-2vcpu-2gb");
  assert.equal(siteModel.runtimeSpecification, "s-1vcpu-1gb");
  assert.equal(siteModel.deploymentScreenshotLight, "");
  assert.equal(siteModel.deploymentScreenshotDark, "");
  assert.deepEqual(siteModel.vars, []);
  expectIso(siteModel.$createdAt, "created site $createdAt");
  passed("site_model_create");

  // Create defaults: no plan list selects the largest host size (function
  // build/runtime) and the reference site-build fallback (s-2vcpu-2gb).
  const defaultFunction = await ok(project, "POST", "/functions", {
    json: functionPayload("default-function"),
  }, 201);
  assert.equal(defaultFunction.buildSpecification, "s-8vcpu-8gb");
  assert.equal(defaultFunction.runtimeSpecification, "s-8vcpu-8gb");
  passed("function_specification_default_no_plan");

  const defaultSite = await ok(project, "POST", "/sites", {
    json: sitePayload("default-site"),
  }, 201);
  assert.equal(defaultSite.buildSpecification, "s-2vcpu-2gb");
  assert.equal(defaultSite.runtimeSpecification, "s-8vcpu-8gb");
  passed("site_specification_default_no_plan");

  // A plan list picks the smallest enabled size for the runtime, and for the
  // site build the same list is the only source.
  const planFunction = await ok(planProject, "POST", "/functions", {
    json: functionPayload("plan-function"),
  }, 201);
  assert.equal(planFunction.buildSpecification, "s-2vcpu-2gb");
  assert.equal(planFunction.runtimeSpecification, "s-1vcpu-1gb");
  const planSite = await ok(planProject, "POST", "/sites", {
    json: sitePayload("plan-site"),
  }, 201);
  assert.equal(planSite.buildSpecification, "s-2vcpu-2gb");
  assert.equal(planSite.runtimeSpecification, "s-1vcpu-1gb");
  passed("plan_specification_defaults");

  const runtimeSpecs = await ok(project, "GET", "/functions/specifications?type=runtimes");
  assert.equal(runtimeSpecs.total, 9);
  assert.deepEqual(
    runtimeSpecs.specifications,
    SPECIFICATIONS.map((specification) => ({ ...specification, enabled: true })),
  );
  assert.deepEqual(
    runtimeSpecs.specifications.map((specification) => Object.keys(specification)),
    SPECIFICATIONS.map(() => ["memory", "cpus", "enabled", "slug"]),
  );
  const buildSpecs = await ok(project, "GET", "/functions/specifications?type=builds");
  assert.deepEqual(buildSpecs, runtimeSpecs);
  const siteSpecs = await ok(project, "GET", "/sites/specifications?type=runtimes");
  assert.deepEqual(siteSpecs, runtimeSpecs);
  const noTotal = await ok(project, "GET", "/functions/specifications?type=runtimes&total=false");
  assert.equal(noTotal.total, 0);
  assert.equal(noTotal.specifications.length, 9);
  await expectParameterMethod(
    "specification_type_bound",
    project,
    "GET",
    "/functions/specifications?type=unknown",
    undefined,
    "type",
    "Value must be one of: runtimes, builds",
  );
  passed("specification_catalog");

  const planRuntimeSpecs = await ok(planProject, "GET", "/functions/specifications?type=runtimes");
  assert.deepEqual(
    planRuntimeSpecs.specifications.map((specification) => specification.slug),
    ["s-1vcpu-1gb", "s-2vcpu-2gb", "s-2vcpu-4gb", "s-4vcpu-4gb", "s-4vcpu-8gb", "s-8vcpu-4gb", "s-8vcpu-8gb"],
  );
  assert.equal(planRuntimeSpecs.specifications[0].enabled, true);
  assert.ok(planRuntimeSpecs.specifications.slice(1).every((specification) => specification.enabled === false));
  const planBuildSpecs = await ok(planProject, "GET", "/sites/specifications?type=builds");
  assert.deepEqual(
    planBuildSpecs.specifications.map((specification) => specification.slug),
    ["s-2vcpu-2gb", "s-2vcpu-4gb", "s-4vcpu-4gb", "s-4vcpu-8gb", "s-8vcpu-4gb", "s-8vcpu-8gb"],
  );
  assert.equal(planBuildSpecs.specifications[0].enabled, true);
  assert.ok(planBuildSpecs.specifications.slice(1).every((specification) => specification.enabled === false));
  passed("plan_specification_catalog");

  // Specification validation: known/unknown, wrong JSON type and plan limits.
  await expectParameter(
    "function_build_specification_invalid",
    project,
    "/functions",
    functionPayload("bad-build-spec", { buildSpecification: "cheap-please" }),
    "buildSpecification",
    specificationMessage(ALL_SLUGS),
  );
  await expectParameter(
    "function_runtime_specification_invalid",
    project,
    "/functions",
    functionPayload("bad-runtime-spec", { runtimeSpecification: "s-2vcpu-512mb" }),
    "runtimeSpecification",
    specificationMessage(ALL_SLUGS),
  );
  for (const [label, value] of [
    ["empty", ""],
    ["number", 2],
    ["array", ["s-1vcpu-512mb"]],
    ["boolean", true],
  ]) {
    await expectParameter(
      "function_build_specification_" + label,
      project,
      "/functions",
      functionPayload("bad-build-spec-" + label, { buildSpecification: value }),
      "buildSpecification",
      specificationMessage(ALL_SLUGS),
    );
  }
  await expectParameter(
    "plan_specification_not_enabled",
    planProject,
    "/functions",
    functionPayload("plan-bad-spec", { runtimeSpecification: "s-8vcpu-8gb" }),
    "runtimeSpecification",
    specificationMessage(["s-1vcpu-1gb"]),
  );
  await expectParameter(
    "plan_build_specification_not_enabled",
    planProject,
    "/sites",
    sitePayload("plan-bad-build", { buildSpecification: "s-8vcpu-8gb" }),
    "buildSpecification",
    specificationMessage(["s-2vcpu-2gb"]),
  );

  // Field bounds: every inclusive maximum is accepted and the next value fails.
  const maxFunction = await ok(project, "POST", "/functions", {
    json: functionPayload("max-function", {
      name: "n".repeat(128),
      description: "d".repeat(1024),
      entrypoint: "e".repeat(1028),
      commands: "c".repeat(8192),
      timeout: 900,
      deploymentRetention: 36500,
      interval: 2147483647,
      scopes: Array.from({ length: 200 }, () => "users.read"),
      providerBranches: Array.from({ length: 100 }, () => "b".repeat(128)),
      providerPaths: Array.from({ length: 100 }, () => "p".repeat(128)),
    }),
  }, 201);
  expectShape(maxFunction, FUNCTION_FIELDS, "maximum function");
  assert.equal(maxFunction.name.length, 128);
  assert.equal(maxFunction.entrypoint.length, 1028);
  assert.equal(maxFunction.commands.length, 8192);
  assert.equal(maxFunction.timeout, 900);
  assert.equal(maxFunction.deploymentRetention, 36500);
  assert.equal(maxFunction.interval, 2147483647);
  assert.equal(maxFunction.scopes.length, 200);
  assert.equal(maxFunction.providerBranches.length, 100);
  assert.equal(maxFunction.providerPaths.length, 100);
  passed("function_field_bounds_maximum");

  const maxSite = await ok(project, "POST", "/sites", {
    json: sitePayload("max-site", {
      name: "n".repeat(128),
      description: "d".repeat(1024),
      installCommand: "i".repeat(8192),
      buildCommand: "b".repeat(8192),
      startCommand: "s".repeat(8192),
      outputDirectory: "o".repeat(8192),
      fallbackFile: "f".repeat(255),
      timeout: 30,
      scopes: Array.from({ length: 200 }, () => "users.read"),
      adapter: "static",
    }),
  }, 201);
  expectShape(maxSite, SITE_FIELDS, "maximum site");
  assert.equal(maxSite.timeout, 30);
  assert.equal(maxSite.fallbackFile.length, 255);
  assert.equal(maxSite.installCommand.length, 8192);
  passed("site_field_bounds_maximum");

  await expectParameter(
    "function_name_empty",
    project,
    "/functions",
    functionPayload("bad-name-empty", { name: "" }),
    "name",
    "Value must be a valid string between 1 and 128 chars",
  );
  await expectParameter(
    "function_name_overflow",
    project,
    "/functions",
    functionPayload("bad-name-overflow", { name: "n".repeat(129) }),
    "name",
    "Value must be a valid string between 1 and 128 chars",
  );
  await expectParameter(
    "function_description_overflow",
    project,
    "/functions",
    functionPayload("bad-description", { description: "d".repeat(1025) }),
    "description",
    "Value must be a valid string and at most 1024 chars",
  );
  await expectParameter(
    "function_entrypoint_overflow",
    project,
    "/functions",
    functionPayload("bad-entrypoint", { entrypoint: "e".repeat(1029) }),
    "entrypoint",
    "Value must be a valid string and at most 1028 chars",
  );
  await expectParameter(
    "function_commands_overflow",
    project,
    "/functions",
    functionPayload("bad-commands", { commands: "c".repeat(8193) }),
    "commands",
    "Value must be a valid string and at most 8192 chars",
  );
  await expectParameter(
    "function_timeout_zero",
    project,
    "/functions",
    functionPayload("bad-timeout-zero", { timeout: 0 }),
    "timeout",
    "Value must be at least 1 and no greater than 900",
  );
  await expectParameter(
    "function_timeout_overflow",
    project,
    "/functions",
    functionPayload("bad-timeout-overflow", { timeout: 901 }),
    "timeout",
    "Value must be at least 1 and no greater than 900",
  );
  await expectParameter(
    "function_retention_negative",
    project,
    "/functions",
    functionPayload("bad-retention-negative", { deploymentRetention: -1 }),
    "deploymentRetention",
    "Value must be at least 0 and no greater than 36500",
  );
  await expectParameter(
    "function_retention_overflow",
    project,
    "/functions",
    functionPayload("bad-retention-overflow", { deploymentRetention: 36501 }),
    "deploymentRetention",
    "Value must be at least 0 and no greater than 36500",
  );
  await expectParameter(
    "function_scopes_overflow",
    project,
    "/functions",
    functionPayload("bad-scopes", { scopes: Array.from({ length: 201 }, () => "users.read") }),
    "scopes",
    "Value must be a valid array with at most 200 elements",
  );
  await expectParameter(
    "function_scope_unknown",
    project,
    "/functions",
    functionPayload("bad-scope-value", { scopes: ["users.nope"] }),
    "scopes",
    "Value must be a valid array with at most 200 elements",
  );
  await expectParameter(
    "function_execute_overflow",
    project,
    "/functions",
    functionPayload("bad-execute", { execute: Array.from({ length: 101 }, () => "any") }),
    "execute",
    "Value must be a valid array with at most 100 elements",
  );
  await expectParameter(
    "function_branch_pattern_empty",
    project,
    "/functions",
    functionPayload("bad-branch-pattern", { providerBranches: [""] }),
    "providerBranches",
    "Value must be a valid array with at most 100 elements",
  );
  await expectParameter(
    "function_branch_pattern_overflow",
    project,
    "/functions",
    functionPayload("bad-branch-overflow", { providerBranches: Array.from({ length: 101 }, () => "main") }),
    "providerBranches",
    "Value must be a valid array with at most 100 elements",
  );
  await expectParameter(
    "function_interval_negative",
    project,
    "/functions",
    functionPayload("bad-interval", { interval: -1 }),
    "interval",
    "Value must be at least 0 and no greater than 2147483647",
  );
  await expectParameter(
    "function_event_invalid",
    project,
    "/functions",
    functionPayload("bad-event", { events: ["unknown.create"] }),
    "events",
    "Value must be a valid array with at most 100 elements",
  );
  await expectParameter(
    "function_schedule_invalid",
    project,
    "/functions",
    functionPayload("bad-schedule", { schedule: "not a cron" }),
    "schedule",
    "String must be a valid cron expression",
  );
  await expectApi(
    "function_schedule_and_interval_conflict",
    project,
    "POST",
    "/functions",
    functionPayload("schedule-conflict", { schedule: "*/5 * * * *", interval: 5 }),
    400,
    "general_argument_invalid",
    'Set either "schedule" or "interval", not both.',
  );
  await expectParameter(
    "function_provider_directory_parent",
    project,
    "/functions",
    functionPayload("bad-root", { providerRootDirectory: "../secrets" }),
    "providerRootDirectory",
    "Value must be a directory inside the repository",
  );
  await expectParameter(
    "function_runtime_unknown",
    project,
    "/functions",
    functionPayload("bad-runtime", { runtime: "node-999" }),
    "runtime",
    "Value must be a supported runtime",
  );
  await expectApi(
    "function_runtime_not_installed",
    project,
    "POST",
    "/functions",
    functionPayload("bad-runtime-installed", { runtime: "node-24" }),
    404,
    "function_runtime_unsupported",
    'Runtime "node-24" is not supported',
  );
  await expectApi(
    "function_repository_without_installation",
    project,
    "POST",
    "/functions",
    functionPayload("bad-vcs", { providerRepositoryId: "repo", providerBranch: "main" }),
    400,
    "general_argument_invalid",
    'When connecting to VCS (Version Control System), you need to provide "installationId" and "providerBranch".',
  );
  await expectApi(
    "function_installation_not_found",
    project,
    "POST",
    "/functions",
    functionPayload("bad-installation", { installationId: "missing" }),
    404,
    "installation_not_found",
    "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.",
  );
  await expectApi(
    "function_template_build_unavailable",
    project,
    "POST",
    "/functions",
    functionPayload("bad-template", { templateRepository: "templates" }),
    501,
    "general_not_implemented",
    "Legacy template builds are unavailable.",
  );

  await expectParameter(
    "site_framework_invalid",
    project,
    "/sites",
    sitePayload("bad-framework", { framework: "not-a-framework" }),
    "framework",
    "Value must be a supported framework",
  );
  await expectParameter(
    "site_framework_missing",
    project,
    "/sites",
    { siteId: "missing-framework", name: "Missing Framework", buildRuntime: "node-22" },
    "framework",
    "Value must be a supported framework",
  );
  await expectParameter(
    "site_build_runtime_missing",
    project,
    "/sites",
    { siteId: "missing-runtime", name: "Missing Runtime", framework: "other" },
    "buildRuntime",
    "Value must be a supported runtime",
  );
  await expectParameter(
    "site_build_runtime_unknown",
    project,
    "/sites",
    sitePayload("bad-build-runtime", { buildRuntime: "node-999" }),
    "buildRuntime",
    "Value must be a supported runtime",
  );
  await expectApi(
    "site_build_runtime_not_installed",
    project,
    "POST",
    "/sites",
    sitePayload("bad-build-runtime-installed", { buildRuntime: "node-24" }),
    400,
    "general_argument_invalid",
    'Runtime "node-24" is not supported',
  );
  await expectParameter(
    "site_timeout_zero",
    project,
    "/sites",
    sitePayload("bad-site-timeout-zero", { timeout: 0 }),
    "timeout",
    "Value must be at least 1 and no greater than 30",
  );
  await expectParameter(
    "site_timeout_overflow",
    project,
    "/sites",
    sitePayload("bad-site-timeout-overflow", { timeout: 31 }),
    "timeout",
    "Value must be at least 1 and no greater than 30",
  );
  await expectParameter(
    "site_install_command_overflow",
    project,
    "/sites",
    sitePayload("bad-install", { installCommand: "i".repeat(8193) }),
    "installCommand",
    "Value must be a valid string and at most 8192 chars",
  );
  await expectParameter(
    "site_fallback_file_overflow",
    project,
    "/sites",
    sitePayload("bad-fallback", { fallbackFile: "f".repeat(256) }),
    "fallbackFile",
    "Value must be a valid string and at most 255 chars",
  );
  await expectParameter(
    "site_adapter_invalid",
    project,
    "/sites",
    sitePayload("bad-adapter", { adapter: "dynamic" }),
    "adapter",
    "Value must be static or ssr",
  );
  await expectApi(
    "site_adapter_not_in_framework",
    project,
    "POST",
    "/sites",
    sitePayload("bad-adapter-framework", { adapter: "ssr" }),
    400,
    "general_argument_invalid",
    "Adapter not supported for the selected framework.",
  );

  // Variable model, secret masking and the function `vars` sub-model.
  const secretVariable = await ok(project, "POST", "/functions/function-model/variables", {
    json: {
      variableId: "secret-variable",
      key: "SECRET",
      description: "Secret proof variable",
      value: "hunter2",
      secret: true,
    },
  }, 201);
  assert.deepEqual([...Object.keys(secretVariable)].sort(), [...VARIABLE_FIELDS].sort());
  assert.equal(secretVariable.$id, "secret-variable");
  assert.equal(secretVariable.key, "SECRET");
  assert.equal(secretVariable.secret, true);
  // Reference `Variable::filter()` nulls a secret value and `Response::output()`
  // (src/Appwrite/Utopia/Response.php) then writes the `value` rule default `''`.
  assert.equal(secretVariable.value, "");
  assert.equal(secretVariable.resourceType, "function");
  assert.equal(secretVariable.resourceId, "function-model");
  assert.equal("$permissions" in secretVariable, false);
  expectIso(secretVariable.$createdAt, "variable $createdAt");
  const readSecret = await ok(project, "GET", "/functions/function-model/variables/secret-variable");
  assert.equal(readSecret.value, "");
  const sealedBefore = await db
    .prepare("SELECT sealed FROM platform_compute_variables WHERE project_id=? AND id='secret-variable'")
    .bind(project)
    .first();
  assert.ok(sealedBefore?.sealed, "the secret value is sealed");
  const redescribed = await ok(project, "PUT", "/functions/function-model/variables/secret-variable", {
    json: { description: "Secret proof variable, renamed" },
  });
  assert.equal(redescribed.value, "");
  const sealedAfter = await db
    .prepare("SELECT sealed FROM platform_compute_variables WHERE project_id=? AND id='secret-variable'")
    .bind(project)
    .first();
  assert.equal(sealedAfter.sealed, sealedBefore.sealed, "a description-only update keeps the sealed secret");
  passed("variable_model_secret");

  const publicVariable = await ok(project, "POST", "/functions/function-model/variables", {
    json: {
      variableId: "public-variable",
      key: "PUBLIC",
      value: "visible",
      secret: false,
    },
  }, 201);
  assert.equal(publicVariable.secret, false);
  assert.equal(publicVariable.value, "visible");
  assert.equal(publicVariable.description, "");
  await wait(5);
  const updatedVariable = await ok(project, "PUT", "/functions/function-model/variables/public-variable", {
    json: { value: "changed" },
  });
  assert.equal(updatedVariable.value, "changed");
  assert.equal(updatedVariable.$createdAt, publicVariable.$createdAt);
  assert.ok(updatedVariable.$updatedAt >= publicVariable.$updatedAt);
  const variables = await ok(project, "GET", "/functions/function-model/variables");
  assert.equal(variables.total, 2);
  assert.equal(variables.variables.length, 2);
  for (const variable of variables.variables) {
    assert.deepEqual([...Object.keys(variable)].sort(), [...VARIABLE_FIELDS].sort());
  }
  const functionWithVars = await ok(project, "GET", "/functions/function-model");
  expectShape(functionWithVars, FUNCTION_FIELDS, "function with vars");
  assert.equal(functionWithVars.vars.length, 2);
  const secretVars = functionWithVars.vars.find((variable) => variable.key === "SECRET");
  assert.equal(secretVars.secret, true);
  assert.equal(secretVars.value, "");
  assert.deepEqual([...Object.keys(secretVars)].sort(), [...VARIABLE_FIELDS].sort());
  assert.equal(functionWithVars.live, false, "changing variables marks the function not live");
  passed("function_vars_submodel");

  // Deployment model, full row and legacy defaults.
  await seedDeployment("function", "function-model", "legacy-deployment", 1, { document: {}, status: "waiting" });
  const legacyDeployment = await ok(project, "GET", "/functions/function-model/deployments/legacy-deployment");
  expectShape(legacyDeployment, DEPLOYMENT_FIELDS, "legacy deployment");
  assert.equal(legacyDeployment.$id, "legacy-deployment");
  assert.equal(legacyDeployment.resourceId, "function-model");
  assert.equal(legacyDeployment.resourceType, "functions");
  assert.equal(legacyDeployment.status, "waiting");
  assert.equal(legacyDeployment.$updatedAt, "");
  assert.equal(legacyDeployment.type, "");
  assert.equal(legacyDeployment.sourceSize, 0);
  assert.equal(legacyDeployment.buildSize, 0);
  assert.equal(legacyDeployment.totalSize, 0);
  assert.equal(legacyDeployment.activate, false);
  assert.equal(legacyDeployment.buildDuration, 0);
  expectIso(legacyDeployment.$createdAt, "legacy deployment $createdAt");
  passed("deployment_model_defaults");

  await seedDeployment("function", "function-model", "ready-deployment", 2, { status: "ready" });
  const readyDeployment = await ok(project, "GET", "/functions/function-model/deployments/ready-deployment");
  expectShape(readyDeployment, DEPLOYMENT_FIELDS, "ready deployment");
  assert.equal(readyDeployment.status, "ready");
  assert.equal(readyDeployment.type, "manual");
  assert.equal(readyDeployment.entrypoint, "index.js");
  assert.equal(readyDeployment.sourceSize, 1024);
  assert.equal(readyDeployment.buildSize, 2048);
  assert.equal(readyDeployment.totalSize, 3072);
  assert.equal(readyDeployment.buildDuration, 7);
  assert.equal(readyDeployment.buildLogs, "built");
  assert.equal(readyDeployment.providerBranch, "");
  assert.equal(readyDeployment.resourceType, "functions");
  expectIso(readyDeployment.$createdAt, "ready deployment $createdAt");
  const deployments = await ok(project, "GET", "/functions/function-model/deployments");
  assert.ok(deployments.total >= 2);
  for (const deployment of deployments.deployments) {
    expectShape(deployment, DEPLOYMENT_FIELDS, "deployment list item");
    assert.ok(DEPLOYMENT_STATUSES.includes(deployment.status));
  }
  passed("deployment_model_full");

  await seedDeployment("site", "site-model", "site-ready-deployment", 1, { status: "ready" });
  const siteDeployment = await ok(project, "GET", "/sites/site-model/deployments/site-ready-deployment");
  expectShape(siteDeployment, DEPLOYMENT_FIELDS, "site deployment");
  assert.equal(siteDeployment.resourceId, "site-model");
  assert.equal(siteDeployment.resourceType, "sites");
  assert.equal(siteDeployment.status, "ready");
  passed("site_deployment_model");

  // Status transitions: cancel from waiting is allowed and idempotent, while
  // ready and failed builds reject cancel with build_already_completed.
  await seedDeployment("function", "function-model", "cancel-waiting", 3, { status: "waiting" });
  const canceled = await ok(project, "PATCH", "/functions/function-model/deployments/cancel-waiting/status", {
    json: {},
  });
  expectShape(canceled, DEPLOYMENT_FIELDS, "canceled deployment");
  assert.equal(canceled.status, "canceled");
  assert.equal(canceled.$updatedAt !== stamp, true);
  assert.match(canceled.buildLogs, /Build has been canceled\./);
  assert.equal(typeof canceled.buildDuration, "number");
  const canceledAgain = await ok(project, "PATCH", "/functions/function-model/deployments/cancel-waiting/status", {
    json: {},
  });
  assert.equal(canceledAgain.status, "canceled");
  passed("deployment_cancel_waiting_idempotent");

  await seedDeployment("function", "function-model", "cancel-failed", 4, { status: "failed" });
  await expectApi(
    "deployment_cancel_failed",
    project,
    "PATCH",
    "/functions/function-model/deployments/cancel-failed/status",
    {},
    400,
    "build_already_completed",
    "Build with the requested ID is already completed and cannot be canceled.",
  );
  await expectApi(
    "deployment_cancel_ready",
    project,
    "PATCH",
    "/functions/function-model/deployments/ready-deployment/status",
    {},
    400,
    "build_already_completed",
    "Build with the requested ID is already completed and cannot be canceled.",
  );

  await seedDeployment("site", "site-model", "site-cancel", 2, { status: "processing" });
  const siteCanceled = await ok(project, "PATCH", "/sites/site-model/deployments/site-cancel/status", {
    json: {},
  });
  assert.equal(siteCanceled.status, "canceled");
  assert.match(siteCanceled.buildLogs, /Build has been canceled\./);
  passed("deployment_cancel_site_processing");

  await db
    .prepare(
      "UPDATE platform_compute_resources SET document=json_set(document,'$.latestDeploymentId','ready-deployment','$.latestDeploymentStatus','ready') WHERE project_id=? AND kind='function' AND id='function-model'",
    )
    .bind(project)
    .run();
  const latest = await ok(project, "GET", "/functions/function-model");
  assert.equal(latest.latestDeploymentId, "ready-deployment");
  assert.equal(latest.latestDeploymentStatus, "ready");
  assert.ok(DEPLOYMENT_STATUSES.includes(latest.latestDeploymentStatus));
  passed("latest_deployment_status");

  await ok(project, "DELETE", "/functions/function-model/deployments/cancel-waiting", {}, 204);
  const missing = await call(project, "GET", "/functions/function-model/deployments/cancel-waiting");
  assert.equal(missing.status, 404);
  assert.equal(missing.body.type, "deployment_not_found");
  assert.equal(missing.body.message, "Deployment with the requested ID could not be found.");
  passed("deployment_delete");

  const models = JSON.parse(readFileSync(new URL("../../compute_models.json", import.meta.url), "utf8"));
  assert.deepEqual(Object.keys(models), ["function", "site", "deployment", "variable"]);
  assert.deepEqual(Object.keys(models.function), FUNCTION_FIELDS);
  assert.deepEqual(Object.keys(models.site), SITE_FIELDS);
  assert.deepEqual(Object.keys(models.deployment), DEPLOYMENT_FIELDS);
  assert.deepEqual(Object.keys(models.variable), VARIABLE_FIELDS);
  passed("model_table_matches_reference");

  process.stdout.write(
    JSON.stringify({
      suite: "compute-models-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
}

try {
  await main();
} finally {
  await runtime.dispose();
}