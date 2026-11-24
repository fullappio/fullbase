// Project-scoped ID proof (M-09).
//
// `platform_project_keys` and `platform_client_registrations` used to make a
// user-supplied ID unique across every project. Migration
// `0139_project_scoped_ids.sql` moves both constraints to `(project_id, id)`.
//
// This proof applies every migration before 0139, seeds existing rows, applies
// 0139 and asserts:
//
//   * existing key/platform rows and their sequence values survive;
//   * no unique index on `id` alone remains, and both tables expose a unique
//     `(project_id, id)` index;
//   * the same key ID and platform ID can be inserted in two projects using the
//     Worker's `ON CONFLICT` statements;
//   * a second insert of the same ID in one project does not add a row;
//   * deleting the row in one project leaves the other project's row intact;
//   * the platform host view and its three triggers still work.
//
// It boots the Worker bundle for the Miniflare runtime but only uses its D1
// binding:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/project-scoped-ids-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-scoped-ids-state
//
// A third argument overrides the migrations directory (useful while another
// worktree owns the Worker build).

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { mkdirSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { resolve } from "node:path";

const [bundle, dataDirectory, migrationsArgument] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-scoped-ids-proof.mjs <worker bundle directory> <local D1 persistence directory> [migrations directory]",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const projectA = "scoped-ids-a";
const projectB = "scoped-ids-b";
const sharedKey = "shared-key";
const sharedPlatform = "shared-platform";
const migrationName = "0139_project_scoped_ids.sql";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "project-scoped-ids-proof:" + scenario, status: "passed" });

rmSync(dataDirectory, { recursive: true, force: true });
mkdirSync(dataDirectory, { recursive: true });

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
  }),
);

/** Split migration files into statements, keeping trigger bodies intact. */
function splitStatements(sql) {
  const statements = [];
  let lines = [];
  let trigger = false;
  const flush = () => {
    const hasSql = lines.some((candidate) => {
      const value = candidate.trim();
      return value !== "" && !value.startsWith("--");
    });
    const statement = lines.join("\n").trim();
    if (hasSql && statement !== "") {
      statements.push(statement);
    }
    lines = [];
    trigger = false;
  };
  for (const line of sql.split(/\r?\n/)) {
    const trimmed = line.trim();
    lines.push(line);
    if (trimmed === "" || trimmed.startsWith("--")) {
      continue;
    }
    if (!trigger) {
      const firstLine = lines.find((candidate) => {
        const value = candidate.trim();
        return value !== "" && !value.startsWith("--");
      });
      trigger = /^CREATE\s+(?:TEMP\s+|TEMPORARY\s+)?TRIGGER\b/i.test(firstLine ?? "");
    }
    if (trigger) {
      if (/^END;\s*$/i.test(line)) {
        flush();
      }
      continue;
    }
    if (trimmed.endsWith(";")) {
      flush();
    }
  }
  flush();
  return statements;
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  const first = async (sql, ...values) => statement(sql, ...values).first();
  const all = async (sql, ...values) => (await statement(sql, ...values).all()).results ?? [];

  const migrationsDirectory = resolve(
    migrationsArgument ?? new URL("../../worker/migrations", import.meta.url).pathname,
  );
  const migrationFiles = readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort();
  assert.ok(migrationFiles.includes(migrationName), `missing ${migrationName}`);

  async function apply(file) {
    const statements = splitStatements(readFileSync(resolve(migrationsDirectory, file), "utf8"));
    for (const [index, sql] of statements.entries()) {
      try {
        await db.prepare(sql).run();
      } catch (error) {
        throw new Error(`${file} statement ${index + 1} failed: ${error}\n${sql.slice(0, 400)}`);
      }
    }
  }

  // Existing state: every migration before 0139, with rows that must survive
  // the platform table rebuild.
  for (const file of migrationFiles.filter((name) => name < migrationName)) {
    await apply(file);
  }

  await db.batch([
    statement(
      "INSERT INTO platform_projects(id,platform_hosts,project_metadata) VALUES(?1,'[]','{}'),(?2,'[]','{}')",
      projectA,
      projectB,
    ),
    statement(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes) VALUES(?1,?2,?3,'[]'),(?4,?5,?6,'[]')",
      projectA,
      "legacy-key-a",
      "a".repeat(64),
      projectB,
      "legacy-key-b",
      "b".repeat(64),
    ),
    statement(
      `INSERT INTO platform_client_registrations(sequence,project_id,id,document)
       VALUES(10,?1,'legacy-platform-a',?2),(20,?3,'legacy-platform-b',?4)`,
      projectA,
      JSON.stringify({ $id: "legacy-platform-a", type: "web", hostname: "legacy-a.example.com" }),
      projectB,
      JSON.stringify({ $id: "legacy-platform-b", type: "web", hostname: "legacy-b.example.com" }),
    ),
  ]);

  await apply(migrationName);
  passed("migration_applied");

  // Existing rows, sequence values and documents survive the rebuild.
  assert.equal(
    (await first("SELECT count(*) AS total FROM platform_project_keys WHERE project_id IN (?1,?2)", projectA, projectB))
      .total,
    2,
  );
  const legacyPlatforms = await all(
    "SELECT sequence,project_id,id,document FROM platform_client_registrations WHERE project_id IN (?1,?2) ORDER BY sequence",
    projectA,
    projectB,
  );
  assert.deepEqual(
    legacyPlatforms.map((row) => [row.sequence, row.project_id, row.id]),
    [
      [10, projectA, "legacy-platform-a"],
      [20, projectB, "legacy-platform-b"],
    ],
  );
  assert.match(legacyPlatforms[0].document, /legacy-a\.example\.com/);
  assert.deepEqual(
    JSON.parse((await first("SELECT platform_hosts FROM platform_projects WHERE id=?1", projectA)).platform_hosts),
    ["legacy-a.example.com"],
  );
  passed("existing_rows_and_sequences_preserved");

  // Uniqueness is (project_id, id) and no longer (id).
  async function uniqueIndexColumns(table) {
    const indexes = await all(`PRAGMA index_list('${table}')`);
    const result = [];
    for (const index of indexes.filter((row) => row.unique === 1)) {
      const columns = await all(`PRAGMA index_info('${index.name}')`);
      result.push(columns.map((column) => column.name));
    }
    return result;
  }
  const keyIndexes = await uniqueIndexColumns("platform_project_keys");
  assert.ok(!keyIndexes.some((columns) => columns.length === 1 && columns[0] === "id"));
  assert.ok(keyIndexes.some((columns) => columns.length === 2 && columns[0] === "project_id" && columns[1] === "id"));
  const platformIndexes = await uniqueIndexColumns("platform_client_registrations");
  assert.ok(!platformIndexes.some((columns) => columns.length === 1 && columns[0] === "id"));
  assert.ok(
    platformIndexes.some((columns) => columns.length === 2 && columns[0] === "project_id" && columns[1] === "id"),
  );
  passed("unique_indexes_are_project_scoped");

  // The Worker's key insert uses ON CONFLICT DO NOTHING (any unique key) and
  // its platform insert targets (project_id,id).
  const insertKey = (project, id, digest) =>
    statement(
      `INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes)
       SELECT ?1,?2,?3,'[]' WHERE 1 ON CONFLICT DO NOTHING RETURNING id`,
      project,
      id,
      digest,
    );
  const insertPlatform = (project, id, document) =>
    statement(
      `INSERT INTO platform_client_registrations(project_id,id,document)
       SELECT ?1,?2,?3 WHERE 1 ON CONFLICT(project_id,id) DO NOTHING RETURNING id`,
      project,
      id,
      document,
    );

  for (const [project, digest, host] of [
    [projectA, "c".repeat(64), "shared-a.example.com"],
    [projectB, "d".repeat(64), "shared-b.example.com"],
  ]) {
    const key = await insertKey(project, sharedKey, digest).run();
    assert.deepEqual(key.results?.map((row) => row.id), [sharedKey]);
    const platform = await insertPlatform(
      project,
      sharedPlatform,
      JSON.stringify({ $id: sharedPlatform, type: "web", hostname: host }),
    ).run();
    assert.deepEqual(platform.results?.map((row) => row.id), [sharedPlatform]);
  }
  assert.equal(
    (
      await first(
        "SELECT count(*) AS total FROM platform_project_keys WHERE id=?1 AND project_id IN (?2,?3)",
        sharedKey,
        projectA,
        projectB,
      )
    ).total,
    2,
  );
  assert.equal(
    (
      await first(
        "SELECT count(*) AS total FROM platform_client_registrations WHERE id=?1 AND project_id IN (?2,?3)",
        sharedPlatform,
        projectA,
        projectB,
      )
    ).total,
    2,
  );
  passed("same_id_allowed_in_two_projects");

  // A duplicate inside one project still conflicts: the UPSERT returns no row.
  const duplicateKey = await insertKey(projectA, sharedKey, "e".repeat(64)).run();
  assert.deepEqual(duplicateKey.results ?? [], []);
  const duplicatePlatform = await insertPlatform(
    projectA,
    sharedPlatform,
    JSON.stringify({ $id: sharedPlatform, type: "web", hostname: "other.example.com" }),
  ).run();
  assert.deepEqual(duplicatePlatform.results ?? [], []);
  assert.equal(
    (await first("SELECT count(*) AS total FROM platform_project_keys WHERE project_id=?1 AND id=?2", projectA, sharedKey))
      .total,
    1,
  );
  assert.equal(
    (
      await first(
        "SELECT count(*) AS total FROM platform_client_registrations WHERE project_id=?1 AND id=?2",
        projectA,
        sharedPlatform,
      )
    ).total,
    1,
  );
  passed("within_project_duplicate_still_conflicts");

  // The old global row's ID can now be reused by another project.
  const reusedKey = await insertKey(projectB, "legacy-key-a", "f".repeat(64)).run();
  assert.deepEqual(reusedKey.results?.map((row) => row.id), ["legacy-key-a"]);
  const reusedPlatform = await insertPlatform(
    projectB,
    "legacy-platform-a",
    JSON.stringify({ $id: "legacy-platform-a", type: "web", hostname: "reused-b.example.com" }),
  ).run();
  assert.deepEqual(reusedPlatform.results?.map((row) => row.id), ["legacy-platform-a"]);
  passed("existing_id_reusable_in_another_project");

  // Delete in A does not affect B, and the host view/triggers still work.
  await statement("DELETE FROM platform_project_keys WHERE project_id=?1 AND id=?2", projectA, sharedKey).run();
  await statement(
    "DELETE FROM platform_client_registrations WHERE project_id=?1 AND id=?2",
    projectA,
    sharedPlatform,
  ).run();
  assert.equal(
    (await first("SELECT count(*) AS total FROM platform_project_keys WHERE project_id=?1 AND id=?2", projectB, sharedKey))
      .total,
    1,
  );
  assert.equal(
    (
      await first(
        "SELECT count(*) AS total FROM platform_client_registrations WHERE project_id=?1 AND id=?2",
        projectB,
        sharedPlatform,
      )
    ).total,
    1,
  );
  assert.ok(!(await first("SELECT platform_hosts FROM platform_projects WHERE id=?1", projectA)).platform_hosts.includes("shared-a"));
  assert.ok((await first("SELECT platform_hosts FROM platform_projects WHERE id=?1", projectB)).platform_hosts.includes("shared-b"));
  assert.equal(
    (await first("SELECT count(*) AS total FROM sqlite_master WHERE type='trigger' AND name LIKE 'platform_client_registration_%'"))
      .total,
    3,
  );
  assert.equal(
    (await first("SELECT count(*) AS total FROM sqlite_master WHERE type='view' AND name='platform_registered_hosts'"))
      .total,
    1,
  );
  passed("delete_and_triggers_stay_project_scoped");

  process.stdout.write(
    JSON.stringify({ suite: "project-scoped-ids-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}