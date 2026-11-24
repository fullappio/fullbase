// Compute deployment lookup index proof.
//
// Deployment lists and deletes are always scoped to one function or site. This
// proof seeds two projects with the same resource IDs plus noise deployments and
// asserts that the D1 planner uses `platform_compute_deployments_by_resource`
// instead of scanning every deployment in the project.
//
// Usage, from the repository root:
//
//   node crates/fullboard/migration/fixtures/compute-deployment-index-proof.mjs \
//     crates/fullboard/worker crates/fullboard/worker/build /tmp/fullboard-compute-index-state

import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [workerDirectory, bundle, dataDirectory] = process.argv.slice(2);
if (!workerDirectory || !bundle || !dataDirectory) {
  throw new Error(
    "Usage: node compute-deployment-index-proof.mjs <worker directory> <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const projectA = "compute-index-a";
const projectB = "compute-index-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (id) => scenarios.push({ id: "compute-deployment-index-proof:" + id, status: "passed" });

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
    bindings: { APP_LOCALE: "en" },
  }),
);

const listQuery = `SELECT d.id FROM platform_compute_deployments d
  JOIN platform_compute_resources r
    ON (r.project_id,r.kind,r.id,r.source_sequence)=(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
  WHERE d.project_id=?1 AND d.resource_kind=?2 AND d.resource_id=?3
  ORDER BY CASE WHEN d.source_sequence NOT GLOB '*[^0-9]*'
                THEN CAST(d.source_sequence AS INTEGER) ELSE d.rowid END DESC,
           d.id DESC
  LIMIT 25`;

try {
  const db = await runtime.getD1Database("PLATFORM");
  const schema = await db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_projects'")
    .first();
  if (!schema) {
    // Only the schema this proof exercises. The full migration chain is applied
    // by Wrangler; replaying every file here would also replay unrelated
    // triggers (and the cross-agent `0139_project_scoped_ids` rebuild).
    const directory = resolve(workerDirectory, "migrations");
    for (const file of [
      "0001_platform.sql",
      "0038_compute_deployment_catalog.sql",
      "0039_static_site_assets.sql",
      "0044_compute_catalog_models.sql",
      "0140_compute_deployment_lookup.sql",
    ]) {
      for (const statement of sqlStatements(readFileSync(resolve(directory, file), "utf8"))) {
        await db.prepare(statement).run();
      }
    }
  }

  const resources = [];
  const deployments = [];
  for (const project of [projectA, projectB]) {
    resources.push(db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project));
    for (const resource of ["target-function", "noise-function", "target-site"]) {
      resources.push(
        db
          .prepare(
            "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,document) VALUES(?,?,?,?,?)",
          )
          .bind(
            project,
            resource === "target-site" ? "site" : "function",
            resource,
            "1",
            JSON.stringify({ $id: resource, name: resource }),
          ),
      );
    }
    // Target: 300 deployments. Each other resource carries 1200, so a whole
    // project scan is two orders of magnitude larger than the indexed page.
    for (let index = 0; index < 1200; index += 1) {
      for (const [resource, kind] of [
        ["target-function", "function"],
        ["noise-function", "function"],
        ["target-site", "site"],
      ]) {
        if (resource === "target-function" && index >= 300) continue;
        deployments.push(
          db
            .prepare(
              "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document) VALUES(?,?,?,?,?,?,?,?,?)",
            )
            .bind(
              project,
              `${resource}-deployment-${String(index).padStart(4, "0")}`,
              kind,
              resource,
              "1",
              String(index + 1),
              Date.parse(stamp) + index,
              "ready",
              JSON.stringify({
                $id: `${resource}-deployment-${String(index).padStart(4, "0")}`,
                resourceId: resource,
                resourceType: `${kind}s`,
                status: "ready",
              }),
            ),
        );
      }
    }
  }
  await db.batch(resources);
  for (let index = 0; index < deployments.length; index += 100) {
    await db.batch(deployments.slice(index, index + 100));
  }

  for (const statement of sqlStatements(
    readFileSync(resolve(workerDirectory, "migrations/0139_compute_deployment_lookup.sql"), "utf8"),
  )) {
    await db.prepare(statement).run();
  }

  const index = await db.prepare("PRAGMA index_info(platform_compute_deployments_by_resource)").all();
  assert.deepEqual(
    index.results.map((row) => row.name),
    ["project_id", "resource_kind", "resource_id", "resource_sequence", "source_sequence", "created_at_ms", "id"],
  );
  passed("index_shape");

  const plan = await db.prepare(`EXPLAIN QUERY PLAN ${listQuery}`).bind(projectA, "function", "target-function").all();
  const details = plan.results.map((row) => String(row.detail));
  assert.ok(
    details.some((detail) => detail.includes("platform_compute_deployments_by_resource") && detail.includes("USING")),
    "the planner uses the resource index: " + details.join(" | "),
  );
  assert.ok(
    !details.some((detail) => /^SCAN platform_compute_deployments\b/.test(detail)),
    "the deployment list no longer scans the project: " + details.join(" | "),
  );
  passed("query_plan_uses_resource_index");

  const page = await db.prepare(listQuery).bind(projectA, "function", "target-function").all();
  assert.equal(page.results.length, 25);
  assert.ok(page.results.every((row) => row.id.startsWith("target-function-deployment-")));
  const first = page.results[0].id;
  assert.equal(first, "target-function-deployment-0299", "newest source sequence first");
  const otherProject = await db.prepare(listQuery).bind(projectB, "function", "target-function").all();
  assert.equal(otherProject.results.length, 25);
  assert.ok(otherProject.results.every((row) => row.id.startsWith("target-function-deployment-")));
  passed("scoped_results_and_order");

  const site = await db.prepare(listQuery).bind(projectA, "site", "target-site").all();
  assert.equal(site.results.length, 25);
  assert.ok(site.results.every((row) => row.id.startsWith("target-site-deployment-")));
  passed("site_resource_lookup");

  process.stdout.write(
    JSON.stringify({ suite: "compute-deployment-index-proof", scope: "candidate", status: "passed", scenarios }) +
      "\n",
  );
} finally {
  await runtime.dispose();
}