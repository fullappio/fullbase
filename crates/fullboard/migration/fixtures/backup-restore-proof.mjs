// Backup/restore proof for the local Miniflare D1/R2 harness.
//
// Usage:
//   node crates/fullboard/migration/fixtures/backup-restore-proof.mjs
//
// `crates/fullboard/migration/src/ops.rs` deliberately has no backup or
// restore command: the operator surface is the local harness
// `crates/fullboard/migration/backup-local.sh` described in
// `docs/backup-restore.md` and drilled in `docs/backup-drill.md`.
//
// The proof synthesizes a v3 Miniflare state with `node:sqlite` and local
// files only (D1 database, R2 metadata database, R2 blobs, DO/cache sentinels
// that must not be backed up), then exercises the real harness:
//
//   * a full `backup` and its automatic verification;
//   * `verify` and an independent Node checksum pass over `manifest.sha256`,
//     `manifest.files` and `d1.sha256`;
//   * the manifest's D1 row counts, migration list, drift (one pending file),
//     R2 inventory and warnings;
//   * `restore` into a fresh directory and exact D1/R2 round-trip equality,
//     including multipart and empty R2 objects and custom metadata;
//   * refusal to restore over a non-empty target without `--force`, with the
//     target left byte-for-byte unchanged;
//   * `restore --force`, which replaces a target containing DO/cache/operator
//     sentinels and returns the same D1/R2 content;
//   * migration-state preservation: restore copies the snapshot's
//     `d1_migrations` exactly and never applies the pending migration;
//   * exact exit codes and failure messages for a corrupted outer manifest, a
//     corrupted D1 snapshot, an inner `d1.sha256` that disagrees with the
//     snapshot, a corrupted R2 blob, a corrupted R2 inventory, an unlisted
//     file, and missing manifest files;
//   * no data loss: the source state and the backup are unchanged after every
//     positive and negative step.
//
// The proof needs Node 22+ with `node:sqlite`, plus the harness prerequisites:
// `bash`, `python3` with the standard `sqlite3` module, and `sha256sum` or
// `shasum`. It never invokes Wrangler or the network. Set KEEP=1 to keep the
// temporary directory.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const TOOL = realpathSync(resolve(HERE, "../backup-local.sh"));
const REPO = resolve(dirname(TOOL), "../../..");
const WORKER = join(REPO, "crates/fullboard/worker");

const BUCKET = "fullboard-files-local";
const D1_HASH = "a".repeat(64);
const R2_HASH = "b".repeat(64);
const D1_RELATIVE = `v3/d1/miniflare-D1DatabaseObject/${D1_HASH}.sqlite`;
const R2_METADATA_RELATIVE = `v3/r2/miniflare-R2BucketObject/${R2_HASH}.sqlite`;

const MIGRATIONS = ["0001_platform.sql", "0002_storage.sql", "0003_later.sql"];
const APPLIED = ["0001_platform.sql", "0002_storage.sql"];
const TABLE_ROWS = {
  d1_migrations: 2,
  notes: 2,
  platform_projects: 2,
  widgets: 3,
};
const TABLE_COUNT = Object.keys(TABLE_ROWS).length;
const TOTAL_ROWS = Object.values(TABLE_ROWS).reduce((sum, rows) => sum + rows, 0);

const BLOB_ONE = Buffer.from("hello backup\n", "utf8");
const BLOB_TWO = Buffer.from([0x00, 0x01, 0x02, 0x03, 0xfe, 0xff, 0x7f, 0x80]);
const PART_A = Buffer.from("part-one|", "utf8");
const PART_B = Buffer.from("part-two", "utf8");
const MULTIPART = Buffer.concat([PART_A, PART_B]);
const R2_OBJECT_COUNT = 4;
const R2_TOTAL_BYTES = BLOB_ONE.length + BLOB_TWO.length + MULTIPART.length;

let scenarios = 0;

function pass(name) {
  scenarios += 1;
  console.log(`pass ${name}`);
}

function sha256Buffer(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
}

function sha256File(path) {
  return sha256Buffer(readFileSync(path));
}

function walkFiles(root) {
  const files = [];
  const visit = (relative) => {
    const absolute = relative ? join(root, relative) : root;
    for (const entry of readdirSync(absolute, { withFileTypes: true })) {
      const child = relative ? `${relative}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        visit(child);
      } else if (entry.isFile()) {
        files.push(child);
      }
    }
  };
  visit("");
  return files.sort();
}

function treeDigest(root) {
  const digest = createHash("sha256");
  for (const relative of walkFiles(root)) {
    digest.update(`${relative}\u0000${sha256File(join(root, relative))}\n`);
  }
  return digest.digest("hex");
}

function quoteIdentifier(name) {
  return `"${name.replaceAll('"', '""')}"`;
}

function encodeValue(value) {
  if (value === null) return "null";
  if (typeof value === "bigint") return `bigint:${value}`;
  if (typeof value === "number") return `number:${String(value)}`;
  if (typeof value === "string") return `string:${value}`;
  if (value instanceof Uint8Array) return `blob:${Buffer.from(value).toString("hex")}`;
  return `${typeof value}:${String(value)}`;
}

// Independent D1 facts: integrity, foreign keys, schema, per-table counts, a
// digest over every row value (including BLOB/REAL/NULL) and the migration
// ledger. Used to compare source, backup snapshot and restored state.
function d1Facts(path) {
  const database = new DatabaseSync(path, { readOnly: true });
  try {
    const integrity = database.prepare("PRAGMA integrity_check").get().integrity_check;
    const foreignKeyViolations = database.prepare("PRAGMA foreign_key_check").all().length;
    const objects = database
      .prepare(
        "SELECT type, name, tbl_name, sql FROM sqlite_master " +
          "WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
      )
      .all();
    const schemaDigest = sha256Buffer(
      objects.map((object) => `${object.type}\u0000${object.name}\u0000${object.tbl_name}\u0000${object.sql ?? ""}`).join("\n"),
    );
    const tableNames = objects.filter((object) => object.type === "table").map((object) => object.name).sort();
    const tables = {};
    const rowDigest = createHash("sha256");
    let rowCount = 0;
    for (const table of tableNames) {
      const rows = database.prepare(`SELECT * FROM ${quoteIdentifier(table)}`).all();
      tables[table] = rows.length;
      rowCount += rows.length;
      const encoded = rows.map((row) => Object.values(row).map(encodeValue).join("\u001f")).sort();
      rowDigest.update(`${table}\u0000${encoded.join("\u001e")}\u0001`);
    }
    const migrations = database
      .prepare("SELECT name FROM d1_migrations ORDER BY id")
      .all()
      .map((row) => row.name);
    return {
      integrity,
      foreignKeyViolations,
      schemaDigest,
      tableNames,
      tables,
      rowCount,
      rowDigest: rowDigest.digest("hex"),
      migrations,
    };
  } finally {
    database.close();
  }
}

function parseJson(text) {
  return text ? JSON.parse(text) : {};
}

// Independent R2 facts from the miniflare metadata SQLite and the
// content-addressed blobs. Multipart objects hash the concatenation of their
// parts; an object with no blob and no parts is the empty object.
function r2FactsAt(r2Root) {
  const metadataDirectory = join(r2Root, "miniflare-R2BucketObject");
  const metadataFiles = readdirSync(metadataDirectory)
    .filter((name) => name.endsWith(".sqlite") && name !== "metadata.sqlite")
    .sort();
  const objects = [];
  for (const metadataFile of metadataFiles) {
    const database = new DatabaseSync(join(metadataDirectory, metadataFile), { readOnly: true });
    try {
      const names = new Set(
        database
          .prepare("SELECT name FROM sqlite_master WHERE type='table'")
          .all()
          .map((row) => row.name),
      );
      if (!names.has("_mf_objects")) continue;
      const parts = new Map();
      if (names.has("_mf_multipart_parts")) {
        for (const row of database
          .prepare("SELECT object_key, part_number, blob_id FROM _mf_multipart_parts ORDER BY object_key, part_number")
          .all()) {
          if (!row.object_key) continue;
          if (!parts.has(row.object_key)) parts.set(row.object_key, []);
          parts.get(row.object_key).push(row.blob_id);
        }
      }
      const rows = database
        .prepare(
          "SELECT key, blob_id, size, etag, uploaded, checksums, http_metadata, custom_metadata " +
            "FROM _mf_objects ORDER BY key",
        )
        .all();
      for (const row of rows) {
        const blobIds = row.blob_id ? [row.blob_id] : (parts.get(row.key) ?? []);
        const body = Buffer.concat(
          blobIds.map((blobId) => readFileSync(join(r2Root, BUCKET, "blobs", blobId))),
        );
        objects.push({
          key: row.key,
          blobId: row.blob_id,
          size: row.size,
          etag: row.etag,
          uploaded: row.uploaded,
          checksums: parseJson(row.checksums),
          httpMetadata: parseJson(row.http_metadata),
          customMetadata: parseJson(row.custom_metadata),
          parts: blobIds.length,
          bodySize: body.length,
          bodySha256: sha256Buffer(body),
          metadata: metadataFile,
        });
      }
    } finally {
      database.close();
    }
  }
  objects.sort((left, right) => left.key.localeCompare(right.key));
  return { metadataFiles, objects };
}

function readManifest(backupDirectory) {
  return JSON.parse(readFileSync(join(backupDirectory, "manifest.json"), "utf8"));
}

function writeManifest(backupDirectory, manifest) {
  writeFileSync(join(backupDirectory, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
}

// Recompute `manifest.files` and `manifest.sha256` over the current payload.
// This simulates a deliberate rewrite that also updates the outer checksum, so
// the proof can reach the harness's inner consistency checks.
function reseal(backupDirectory) {
  const manifest = readManifest(backupDirectory);
  const payload = walkFiles(backupDirectory).filter(
    (relative) => relative !== "manifest.json" && relative !== "manifest.sha256",
  );
  manifest.files = payload.map((relative) => ({
    path: relative,
    size: statSync(join(backupDirectory, relative)).size,
    sha256: sha256File(join(backupDirectory, relative)),
  }));
  writeManifest(backupDirectory, manifest);
  const sealed = walkFiles(backupDirectory).filter((relative) => relative !== "manifest.sha256");
  writeFileSync(
    join(backupDirectory, "manifest.sha256"),
    sealed.map((relative) => `${sha256File(join(backupDirectory, relative))}  ${relative}`).join("\n") + "\n",
  );
}

function expectSuccess(result, label) {
  assert.equal(
    result.status,
    0,
    `${label}: expected exit 0, got ${result.status}\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
  );
}

function expectFailure(result, expectedLastLine, label) {
  assert.equal(
    result.status,
    1,
    `${label}: expected exit 1, got ${result.status}\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
  );
  const lines = result.stderr.replace(/\n$/, "").split("\n");
  assert.equal(
    lines.at(-1),
    expectedLastLine,
    `${label}: stderr did not end with the exact failure message\nstderr:\n${result.stderr}`,
  );
}

function category(name) {
  // Group console output without changing the number of executed assertions.
  console.log(`\n[${name}]`);
}

function main() {
  assert.ok(existsSync(TOOL), `missing harness: ${TOOL}`);
  const python = spawnSync("python3", ["-c", "import sqlite3"], { encoding: "utf8", timeout: 60_000 });
  assert.equal(
    python.status,
    0,
    "prerequisite missing: python3 with the sqlite3 module is required by backup-local.sh",
  );

  const work = mkdtempSync(join(tmpdir(), "fullboard backup restore proof "));
  let completed = false;
  try {
    const state = join(work, "state");
    const d1Directory = join(state, "v3/d1/miniflare-D1DatabaseObject");
    const r2Root = join(state, "v3/r2");
    const r2MetadataDirectory = join(r2Root, "miniflare-R2BucketObject");
    const migrationsDirectory = join(work, "migrations");
    const backup = join(work, "backup");
    const restored = join(work, "restored");

    const environment = {
      ...process.env,
      FULLBOARD_BACKUP_MIGRATIONS_DIR: migrationsDirectory,
    };
    // The harness must select the fixture's only application database and must
    // not be steered by an inherited environment.
    for (const name of [
      "FULLBOARD_BACKUP_D1_FILE",
      "FULLBOARD_BACKUP_WRANGLER",
      "FULLBOARD_BACKUP_WRANGLER_CONFIG",
      "FULLBOARD_BACKUP_D1_NAME",
      "FULLBOARD_WORKER_DIR",
    ]) {
      delete environment[name];
    }
    const run = (args) => {
      const result = spawnSync("bash", [TOOL, ...args], {
        cwd: work,
        encoding: "utf8",
        env: environment,
        maxBuffer: 16 * 1024 * 1024,
        timeout: 300_000,
      });
      if (result.error) throw result.error;
      return result;
    };

    // -----------------------------------------------------------------------
    // Seed a Miniflare v3 state entirely with node:sqlite and local files.
    // -----------------------------------------------------------------------
    category("fixture");
    mkdirSync(d1Directory, { recursive: true });
    const d1Path = join(state, D1_RELATIVE);

    const d1 = new DatabaseSync(d1Path);
    d1.exec(`
      PRAGMA foreign_keys = ON;
      PRAGMA journal_mode = DELETE;

      CREATE TABLE d1_migrations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT UNIQUE,
        applied_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
      );
      INSERT INTO d1_migrations (name) VALUES ('0001_platform.sql');
      INSERT INTO d1_migrations (name) VALUES ('0002_storage.sql');

      CREATE TABLE platform_projects (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL
      );
      INSERT INTO platform_projects (id, name) VALUES ('console', 'Console');
      INSERT INTO platform_projects (id, name) VALUES ('alpha', 'Alpha');

      CREATE TABLE widgets (
        id INTEGER PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        weight REAL,
        active INTEGER,
        payload BLOB
      );
      CREATE INDEX widgets_by_name ON widgets(name);

      CREATE TABLE notes (
        id INTEGER PRIMARY KEY,
        body TEXT NOT NULL
      );
    `);
    const insertWidget = d1.prepare(
      "INSERT INTO widgets (id, project_id, name, weight, active, payload) VALUES (?, ?, ?, ?, ?, ?)",
    );
    insertWidget.run(1, "console", "alpha", 1.5, 1, Buffer.from([0x00, 0x01, 0xff]));
    insertWidget.run(2, "alpha", "beta", -2.25, 0, null);
    insertWidget.run(3, "alpha", "gamma", null, null, null);
    const insertNote = d1.prepare("INSERT INTO notes (id, body) VALUES (?, ?)");
    insertNote.run(1, "ligne accentuée\nsecond line");
    insertNote.run(2, "plain");
    d1.exec("PRAGMA journal_mode = DELETE");
    d1.close();

    // Miniflare's D1 namespace database is not the application database and
    // must not be selected by the harness.
    const d1Namespace = new DatabaseSync(join(d1Directory, "metadata.sqlite"));
    d1Namespace.exec("CREATE TABLE _cf_KV (key TEXT PRIMARY KEY, value BLOB)");
    d1Namespace.close();

    mkdirSync(join(r2Root, BUCKET, "blobs"), { recursive: true });
    mkdirSync(r2MetadataDirectory, { recursive: true });
    for (const [name, body] of [
      ["blob-one", BLOB_ONE],
      ["blob-two", BLOB_TWO],
      ["part-a", PART_A],
      ["part-b", PART_B],
    ]) {
      writeFileSync(join(r2Root, BUCKET, "blobs", name), body);
    }

    const r2Metadata = new DatabaseSync(join(r2MetadataDirectory, `${R2_HASH}.sqlite`));
    r2Metadata.exec(`
      CREATE TABLE _mf_objects (
        key TEXT PRIMARY KEY,
        blob_id TEXT,
        version TEXT NOT NULL,
        size INTEGER NOT NULL,
        etag TEXT NOT NULL,
        uploaded INTEGER NOT NULL,
        checksums TEXT NOT NULL,
        http_metadata TEXT NOT NULL,
        custom_metadata TEXT NOT NULL
      );
      CREATE TABLE _mf_multipart_parts (
        object_key TEXT NOT NULL,
        part_number INTEGER NOT NULL,
        blob_id TEXT NOT NULL,
        PRIMARY KEY (object_key, part_number)
      );
    `);
    const insertObject = r2Metadata.prepare(
      "INSERT INTO _mf_objects " +
        "(key, blob_id, version, size, etag, uploaded, checksums, http_metadata, custom_metadata) " +
        "VALUES (?, ?, 'v1', ?, ?, ?, '{}', ?, ?)",
    );
    insertObject.run(
      "fullboard/files/abc",
      "blob-one",
      BLOB_ONE.length,
      "etag-one",
      1,
      JSON.stringify({ contentType: "application/pdf" }),
      JSON.stringify({
        "open-ssl-cipher": "aes-256-gcm-segmented",
        "open-ssl-key": "wrapped-key",
        "open-ssl-version": "1",
      }),
    );
    insertObject.run(
      "site/index.html",
      "blob-two",
      BLOB_TWO.length,
      "etag-two",
      2,
      JSON.stringify({ contentType: "text/html; charset=utf-8" }),
      JSON.stringify({ k: "v" }),
    );
    insertObject.run(
      "fullboard/files/empty",
      null,
      0,
      "etag-empty",
      3,
      "{}",
      "{}",
    );
    insertObject.run(
      "fullboard/files/multipart",
      null,
      MULTIPART.length,
      "etag-multipart",
      4,
      JSON.stringify({ contentType: "text/plain" }),
      JSON.stringify({ multipart: "yes" }),
    );
    const insertPart = r2Metadata.prepare(
      "INSERT INTO _mf_multipart_parts (object_key, part_number, blob_id) VALUES (?, ?, ?)",
    );
    insertPart.run("fullboard/files/multipart", 1, "part-a");
    insertPart.run("fullboard/files/multipart", 2, "part-b");
    r2Metadata.close();

    const r2Namespace = new DatabaseSync(join(r2MetadataDirectory, "metadata.sqlite"));
    r2Namespace.exec("CREATE TABLE _cf_ALARM (actor_id TEXT PRIMARY KEY, scheduled_time INTEGER, actor_name TEXT)");
    r2Namespace.close();

    // State the backup intentionally excludes. A fresh restore must not create
    // it and `--force` must remove it from an existing target.
    mkdirSync(join(state, "v3/do/fullboard-Realtime"), { recursive: true });
    const durableObject = new DatabaseSync(join(state, "v3/do/fullboard-Realtime/metadata.sqlite"));
    durableObject.exec("CREATE TABLE sentinel (id INTEGER PRIMARY KEY)");
    durableObject.exec("INSERT INTO sentinel DEFAULT VALUES");
    durableObject.close();
    mkdirSync(join(state, "v3/cache"), { recursive: true });
    writeFileSync(join(state, "v3/cache/sentinel.txt"), "cache state is not backed up\n");

    mkdirSync(migrationsDirectory, { recursive: true });
    writeFileSync(join(migrationsDirectory, MIGRATIONS[0]), "-- already applied\n");
    writeFileSync(join(migrationsDirectory, MIGRATIONS[1]), "-- already applied\n");
    writeFileSync(join(migrationsDirectory, MIGRATIONS[2]), "CREATE TABLE later_table (id INTEGER PRIMARY KEY);\n");

    const sourceFacts = d1Facts(d1Path);
    assert.deepEqual(sourceFacts.tables, TABLE_ROWS);
    assert.equal(sourceFacts.rowCount, TOTAL_ROWS);
    assert.deepEqual(sourceFacts.migrations, APPLIED);
    assert.equal(sourceFacts.integrity, "ok");
    assert.equal(sourceFacts.foreignKeyViolations, 0);
    assert.equal(sourceFacts.tableNames.includes("later_table"), false);
    const sourceR2Facts = r2FactsAt(r2Root);
    assert.equal(sourceR2Facts.objects.length, R2_OBJECT_COUNT);
    const sourceDigest = treeDigest(state);
    pass("synthetic v3 state seeded: D1, R2 metadata/blobs, DO and cache sentinels");

    // `tables` is the harness's read-only view of the source state.
    const tablesResult = run(["tables", state]);
    expectSuccess(tablesResult, "tables on the source state");
    const tablesLines = [
      `d1_migrations\t${TABLE_ROWS.d1_migrations}`,
      `notes\t${TABLE_ROWS.notes}`,
      `platform_projects\t${TABLE_ROWS.platform_projects}`,
      `widgets\t${TABLE_ROWS.widgets}`,
      "INTEGRITY\tok",
      `TABLES\t${TABLE_COUNT}`,
      `TOTAL\t${TOTAL_ROWS}`,
      `MIGRATIONS\t${APPLIED.length}`,
    ];
    assert.equal(tablesResult.stdout, `${tablesLines.join("\n")}\n`);
    pass("tables reports the seeded row counts and migration count");

    // -----------------------------------------------------------------------
    // Backup: refuse a non-empty output, then take a full backup.
    // -----------------------------------------------------------------------
    category("backup");
    const blocked = join(work, "backup-blocked");
    mkdirSync(blocked);
    writeFileSync(join(blocked, "operator-note.txt"), "must not be overwritten\n");
    const blockedBackup = run(["backup", state, blocked, "--no-wrangler"]);
    expectFailure(
      blockedBackup,
      `backup-local: output directory is not empty: ${blocked}`,
      "backup refuses a non-empty output directory",
    );
    assert.equal(blockedBackup.stdout, "");
    assert.equal(readFileSync(join(blocked, "operator-note.txt"), "utf8"), "must not be overwritten\n");
    assert.equal(existsSync(join(blocked, "manifest.json")), false);
    pass("backup refuses a non-empty output directory (exit 1, target untouched)");

    const backupResult = run(["backup", state, backup, "--no-wrangler"]);
    expectSuccess(backupResult, "full backup");
    const summaryLines = [
      `D1: ${TOTAL_ROWS} rows in ${TABLE_COUNT} tables, ${APPLIED.length} migrations, integrity ok`,
      `D1 migrations: ${APPLIED.length} applied, ${MIGRATIONS.length} files in the repo, ${
        MIGRATIONS.length - APPLIED.length
      } pending, 0 unknown`,
      `R2: ${R2_OBJECT_COUNT} objects in 1 bucket(s), ${R2_TOTAL_BYTES} bytes`,
      "Warnings: 1 (see manifest.json)",
    ];
    assert.equal(
      backupResult.stdout,
      [
        `backup-local: snapshotting D1 from ${state}`,
        `backup-local: D1 snapshot (mode=ro) from ${D1_RELATIVE}`,
        "backup-local: snapshotting R2 metadata",
        "backup-local: copying R2 blobs",
        `backup-local: wrote ${backup}`,
        ...summaryLines,
        `backup-local: verified ${backup}`,
      ].join("\n") + "\n",
    );
    assert.equal(
      backupResult.stderr,
      `warning: Durable Object state (${state}/v3/do) is not backed up; see docs/backup-restore.md\n`,
    );
    pass("full backup writes and auto-verifies the expected summary (exit 0)");

    // The backup directory contains the D1 snapshot, the whole R2 tree and the
    // manifests, and excludes DO/cache and D1 namespace state.
    const backupFiles = walkFiles(backup);
    for (const required of [
      "manifest.json",
      "manifest.sha256",
      "warnings.txt",
      "d1/database.sqlite",
      "d1/info.json",
      "d1/migrations.txt",
      "d1/snapshot.status",
      "d1/summary.tsv",
      "d1/tables.tsv",
      "d1/wrangler-export.status",
      "r2/info.json",
      "r2/objects.jsonl",
      `r2/state/${R2_METADATA_RELATIVE}`,
      `r2/state/v3/r2/miniflare-R2BucketObject/metadata.sqlite`,
    ]) {
      assert.equal(backupFiles.includes(required), true, `backup is missing ${required}`);
    }
    assert.equal(backupFiles.some((relative) => relative.includes("v3/do")), false);
    assert.equal(backupFiles.some((relative) => relative.includes("v3/cache")), false);
    assert.equal(backupFiles.some((relative) => relative.includes("d1/miniflare-D1DatabaseObject/metadata.sqlite")), false);
    pass("backup contains the D1 snapshot and full R2 tree, but not DO/cache/D1 namespace state");

    const backupDigest = treeDigest(backup);
    const manifest = readManifest(backup);
    assert.equal(manifest.format, "fullboard-local-backup");
    assert.equal(manifest.formatVersion, 1);
    assert.equal(manifest.layout, "miniflare-v3");
    assert.equal(manifest.state, basename(state));
    assert.match(manifest.createdUtc, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/);
    assert.equal(manifest.d1.relativePath, D1_RELATIVE);
    assert.equal(manifest.d1.integrity, "ok");
    assert.equal(manifest.d1.rowCount, TOTAL_ROWS);
    assert.equal(manifest.d1.migrationCount, APPLIED.length);
    assert.deepEqual(manifest.d1.migrations, APPLIED);
    assert.deepEqual(
      manifest.d1.tables,
      Object.entries(TABLE_ROWS).map(([name, rows]) => ({ name, rows })),
    );
    assert.equal(manifest.d1.repoMigrationCount, MIGRATIONS.length);
    assert.deepEqual(manifest.d1.migrationDrift, {
      missingFromDatabase: ["0003_later.sql"],
      unknownInDatabase: [],
    });
    assert.equal(manifest.d1.snapshotMethod, "mode=ro");
    assert.equal(manifest.d1.wranglerExport, "skipped: --no-wrangler");
    assert.equal(manifest.d1.sha256, sha256File(join(backup, "d1/database.sqlite")));
    assert.equal(manifest.d1.size, statSync(join(backup, "d1/database.sqlite")).size);
    assert.equal(manifest.r2.objectCount, R2_OBJECT_COUNT);
    assert.equal(manifest.r2.totalBytes, R2_TOTAL_BYTES);
    assert.deepEqual(manifest.r2.missingBlobs, []);
    assert.deepEqual(manifest.r2.metadataSnapshots, [R2_METADATA_RELATIVE]);
    assert.deepEqual(manifest.r2.warnings, []);
    assert.deepEqual(manifest.r2.buckets, [
      {
        name: BUCKET,
        objects: R2_OBJECT_COUNT,
        bytes: R2_TOTAL_BYTES,
        metadataRelativePath: R2_METADATA_RELATIVE,
      },
    ]);
    assert.deepEqual(manifest.warnings, ["Durable Object state (v3/do) is not included in the backup"]);
    assert.equal(manifest.limits.length, 5);
    assert.equal(manifest.limits.some((limit) => limit.includes("Whole-database restore only")), true);
    assert.equal(readFileSync(join(backup, "warnings.txt"), "utf8"), "Durable Object state (v3/do) is not included in the backup\n");
    assert.equal(readFileSync(join(backup, "d1/snapshot.status"), "utf8"), "mode=ro\n");
    assert.equal(readFileSync(join(backup, "d1/wrangler-export.status"), "utf8"), "skipped: --no-wrangler\n");
    assert.equal(readFileSync(join(backup, "d1/migrations.txt"), "utf8"), `${APPLIED.join("\n")}\n`);
    assert.equal(
      readFileSync(join(backup, "d1/tables.tsv"), "utf8"),
      `d1_migrations\t${TABLE_ROWS.d1_migrations}\nnotes\t${TABLE_ROWS.notes}\n` +
        `platform_projects\t${TABLE_ROWS.platform_projects}\nwidgets\t${TABLE_ROWS.widgets}\n`,
    );
    assert.equal(
      readFileSync(join(backup, "d1/summary.tsv"), "utf8"),
      `INTEGRITY\tok\nTABLES\t${TABLE_COUNT}\nTOTAL\t${TOTAL_ROWS}\nMIGRATIONS\t${APPLIED.length}\n`,
    );
    assert.equal(JSON.stringify(manifest).includes(work), false, "manifest must not contain absolute work paths");
    pass("manifest records exact D1 counts/migrations/drift, R2 inventory, warning and limits");

    // Independent checksum pass: every payload file is sealed, manifest.json is
    // sealed, nothing else is, and the inner D1 digest agrees with the file.
    const sealedLines = readFileSync(join(backup, "manifest.sha256"), "utf8").replace(/\n$/, "").split("\n");
    const sealedEntries = sealedLines.map((line) => {
      const match = /^([0-9a-f]{64})  (.+)$/.exec(line);
      assert.ok(match, `manifest.sha256 line has the sha256sum format: ${line}`);
      return { sha256: match[1], path: match[2] };
    });
    const sealedPaths = sealedEntries.map((entry) => entry.path);
    assert.deepEqual(sealedPaths, backupFiles.filter((relative) => relative !== "manifest.sha256"));
    for (const entry of sealedEntries) {
      assert.equal(entry.sha256, sha256File(join(backup, entry.path)), `sealed checksum for ${entry.path}`);
    }
    assert.equal(sealedPaths.includes("manifest.json"), true);
    assert.equal(sealedPaths.includes("manifest.sha256"), false);
    assert.deepEqual(
      manifest.files.map((file) => file.path),
      backupFiles.filter((relative) => relative !== "manifest.json" && relative !== "manifest.sha256"),
    );
    for (const file of manifest.files) {
      assert.equal(file.size, statSync(join(backup, file.path)).size, `recorded size for ${file.path}`);
      assert.equal(file.sha256, sha256File(join(backup, file.path)), `recorded checksum for ${file.path}`);
    }
    pass("independent checksum pass: manifest.sha256 covers every payload file and matches disk");

    const verifyResult = run(["verify", backup]);
    expectSuccess(verifyResult, "verify the fresh backup");
    assert.equal(
      verifyResult.stdout,
      [`backup-local: verified ${backup}`, ...summaryLines].join("\n") + "\n",
    );
    assert.equal(verifyResult.stderr, "");
    pass("verify accepts the fresh backup with the exact expected summary (exit 0)");

    // The backup is self-contained: copy it elsewhere and verify again.
    const portable = join(work, "portable-backup");
    cpSync(backup, portable, { recursive: true });
    expectSuccess(run(["verify", portable]), "verify a copied backup");
    pass("a backup copied to another path verifies identically (relative manifest paths)");

    // -----------------------------------------------------------------------
    // Restore into a fresh state and prove exact D1/R2 equality.
    // -----------------------------------------------------------------------
    category("restore");
    const restoreResult = run(["restore", backup, restored]);
    expectSuccess(restoreResult, "restore into a fresh state");
    assert.equal(
      restoreResult.stdout,
      [
        `backup-local: verified ${backup}`,
        `backup-local: restored ${backup} -> ${restored}`,
        ...tablesLines,
        `D1 file: ${restored}/${D1_RELATIVE}`,
        `Start Wrangler with the config that owns this state (default: ${WORKER}).`,
      ].join("\n") + "\n",
    );
    assert.equal(
      restoreResult.stderr,
      "warning: Durable Object state, queues, cache and KV were not restored; see docs/backup-restore.md\n",
    );
    pass("restore into a fresh state succeeds with the exact row/migration summary (exit 0)");

    const expectedRestoredFiles = [
      D1_RELATIVE,
      ...walkFiles(join(backup, "r2/state/v3/r2")).map((relative) => `v3/r2/${relative}`),
    ].sort();
    assert.deepEqual(walkFiles(restored), expectedRestoredFiles);
    assert.equal(existsSync(join(restored, "v3/do")), false);
    assert.equal(existsSync(join(restored, "v3/cache")), false);
    assert.equal(existsSync(join(state, "v3/do/fullboard-Realtime/metadata.sqlite")), true);
    pass("restored state contains only the D1 snapshot and R2 tree: no DO or cache state");

    const restoredD1Path = join(restored, D1_RELATIVE);
    assert.equal(sha256File(restoredD1Path), sha256File(join(backup, "d1/database.sqlite")));
    assert.equal(sha256File(restoredD1Path), manifest.d1.sha256);
    const backupFacts = d1Facts(join(backup, "d1/database.sqlite"));
    const restoredFacts = d1Facts(restoredD1Path);
    assert.deepEqual(backupFacts, sourceFacts);
    assert.deepEqual(restoredFacts, sourceFacts);
    assert.equal(restoredFacts.tableNames.includes("later_table"), false);
    pass("D1 round trip: source == backup == restored (integrity, FK, schema, rows, migrations)");

    const backupR2Facts = r2FactsAt(join(backup, "r2/state/v3/r2"));
    const restoredR2Facts = r2FactsAt(join(restored, "v3/r2"));
    assert.deepEqual(backupR2Facts, sourceR2Facts);
    assert.deepEqual(restoredR2Facts, sourceR2Facts);
    assert.equal(treeDigest(join(backup, "r2/state/v3/r2")), treeDigest(join(restored, "v3/r2")));
    const restoredAbc = restoredR2Facts.objects.find((object) => object.key === "fullboard/files/abc");
    assert.equal(restoredAbc.customMetadata["open-ssl-version"], "1");
    assert.equal(restoredAbc.customMetadata["open-ssl-cipher"], "aes-256-gcm-segmented");
    assert.equal(restoredAbc.httpMetadata.contentType, "application/pdf");
    const restoredSite = restoredR2Facts.objects.find((object) => object.key === "site/index.html");
    assert.equal(restoredSite.customMetadata.k, "v");
    assert.equal(restoredSite.httpMetadata.contentType, "text/html; charset=utf-8");
    const restoredEmpty = restoredR2Facts.objects.find((object) => object.key === "fullboard/files/empty");
    assert.equal(restoredEmpty.parts, 0);
    assert.equal(restoredEmpty.bodySize, 0);
    assert.equal(restoredEmpty.bodySha256, sha256Buffer(Buffer.alloc(0)));
    const restoredMultipart = restoredR2Facts.objects.find(
      (object) => object.key === "fullboard/files/multipart",
    );
    assert.equal(restoredMultipart.parts, 2);
    assert.equal(restoredMultipart.bodySha256, sha256Buffer(MULTIPART));
    assert.equal(restoredMultipart.customMetadata.multipart, "yes");
    pass("R2 round trip: metadata, custom/http metadata, multipart, empty object and blob bytes equal");

    const restoredTables = run(["tables", restored]);
    expectSuccess(restoredTables, "tables on the restored state");
    assert.equal(restoredTables.stdout, tablesResult.stdout);
    pass("migration state is preserved: 2 applied, pending 0003 is not applied, later_table absent");

    // -----------------------------------------------------------------------
    // Non-empty target: refuse without --force, then replace with --force.
    // -----------------------------------------------------------------------
    category("refusals and force");
    writeFileSync(join(restored, "operator-note.txt"), "survives until --force\n");
    mkdirSync(join(restored, "v3/cache"), { recursive: true });
    writeFileSync(join(restored, "v3/cache/restored-only.txt"), "not part of the backup\n");
    const restoredBeforeRefusal = treeDigest(restored);
    const refused = run(["restore", backup, restored]);
    expectFailure(
      refused,
      `backup-local: target directory is not empty: ${restored} (use --force to replace it)`,
      "restore refuses a non-empty target without --force",
    );
    assert.equal(refused.stdout, `backup-local: verified ${backup}\n`);
    assert.equal(treeDigest(restored), restoredBeforeRefusal, "a refused restore must not modify the target");
    assert.equal(readFileSync(join(restored, "operator-note.txt"), "utf8"), "survives until --force\n");
    assert.equal(readFileSync(join(restored, "v3/cache/restored-only.txt"), "utf8"), "not part of the backup\n");
    pass("restore refuses a non-empty target (exit 1) and leaves every target file unchanged");

    const forced = run(["restore", backup, restored, "--force"]);
    expectSuccess(forced, "restore --force over a non-empty target");
    assert.equal(forced.stdout.includes(`backup-local: --force: deleting ${restored}\n`), true);
    assert.equal(forced.stdout.includes(`backup-local: restored ${backup} -> ${restored}\n`), true);
    assert.equal(
      forced.stderr,
      "warning: Durable Object state, queues, cache and KV were not restored; see docs/backup-restore.md\n",
    );
    assert.deepEqual(walkFiles(restored), expectedRestoredFiles);
    assert.equal(existsSync(join(restored, "operator-note.txt")), false);
    assert.equal(existsSync(join(restored, "v3/cache")), false);
    assert.deepEqual(d1Facts(join(restored, D1_RELATIVE)), sourceFacts);
    assert.deepEqual(r2FactsAt(join(restored, "v3/r2")), sourceR2Facts);
    const restoredDigest = treeDigest(restored);
    pass("restore --force replaces the non-empty target and reproduces the exact D1/R2 state");

    // -----------------------------------------------------------------------
    // Corrupted manifest/checksum refusals. Every case is a copy; the source
    // state and the original backup must remain untouched.
    // -----------------------------------------------------------------------
    category("corruption");
    const copyBackup = (name) => {
      const destination = join(work, name);
      cpSync(backup, destination, { recursive: true });
      return destination;
    };

    const corruptManifest = copyBackup("corrupt-manifest");
    const corruptManifestJson = readManifest(corruptManifest);
    corruptManifestJson.d1.rowCount += 1;
    writeManifest(corruptManifest, corruptManifestJson);
    const corruptManifestMessage = `backup-local: checksum verification failed for ${corruptManifest}`;
    expectFailure(
      run(["verify", corruptManifest]),
      corruptManifestMessage,
      "verify rejects a manifest edited without re-signing",
    );
    const corruptManifestTarget = join(work, "restore-corrupt-manifest");
    expectFailure(
      run(["restore", corruptManifest, corruptManifestTarget]),
      corruptManifestMessage,
      "restore rejects a manifest edited without re-signing",
    );
    assert.equal(existsSync(corruptManifestTarget), false);
    pass("corrupted manifest without a new manifest.sha256 is refused by verify and restore (exit 1)");

    const corruptD1 = copyBackup("corrupt-d1-payload");
    appendFileSync(join(corruptD1, "d1/database.sqlite"), Buffer.from([0x00]));
    expectFailure(
      run(["verify", corruptD1]),
      `backup-local: checksum verification failed for ${corruptD1}`,
      "verify rejects a corrupted D1 snapshot",
    );
    pass("corrupted D1 snapshot bytes are refused by the outer checksum (exit 1)");

    const innerChecksum = copyBackup("corrupt-inner-d1-checksum");
    const innerChecksumJson = readManifest(innerChecksum);
    innerChecksumJson.d1.sha256 = "0".repeat(64);
    writeManifest(innerChecksum, innerChecksumJson);
    reseal(innerChecksum);
    const innerChecksumMessage = "backup-local: D1 snapshot checksum does not match the manifest";
    expectFailure(
      run(["verify", innerChecksum]),
      innerChecksumMessage,
      "verify rejects an inner d1.sha256 that disagrees with the snapshot",
    );
    const innerChecksumTarget = join(work, "restore-corrupt-inner-checksum");
    expectFailure(
      run(["restore", innerChecksum, innerChecksumTarget]),
      innerChecksumMessage,
      "restore rejects an inner d1.sha256 that disagrees with the snapshot",
    );
    assert.equal(existsSync(innerChecksumTarget), false);
    pass("a re-signed outer manifest cannot hide a wrong inner d1.sha256 (exit 1)");

    const corruptR2Object = copyBackup("corrupt-r2-object");
    const corruptBlobPath = join(corruptR2Object, "r2/state/v3/r2", BUCKET, "blobs", "blob-one");
    const corruptBlob = readFileSync(corruptBlobPath);
    corruptBlob[0] ^= 0xff;
    writeFileSync(corruptBlobPath, corruptBlob);
    reseal(corruptR2Object);
    expectFailure(
      run(["verify", corruptR2Object]),
      "backup-local: R2 object list changed since the backup was written",
      "verify rejects an R2 blob changed with a re-signed payload",
    );
    pass("same-length R2 blob corruption with a re-signed manifest is refused (exit 1)");

    const corruptR2Inventory = copyBackup("corrupt-r2-inventory");
    const corruptR2InfoPath = join(corruptR2Inventory, "r2/info.json");
    const corruptR2Info = JSON.parse(readFileSync(corruptR2InfoPath, "utf8"));
    corruptR2Info.totalBytes += 1;
    writeFileSync(corruptR2InfoPath, `${JSON.stringify(corruptR2Info, null, 2)}\n`);
    reseal(corruptR2Inventory);
    expectFailure(
      run(["verify", corruptR2Inventory]),
      "backup-local: R2 inventory changed since the backup was written",
      "verify rejects a tampered R2 inventory",
    );
    pass("tampered r2/info.json with a re-signed manifest is refused (exit 1)");

    const unlisted = copyBackup("corrupt-unlisted-file");
    writeFileSync(join(unlisted, "operator-note.txt"), "not listed in manifest.files\n");
    const unlistedResult = run(["verify", unlisted]);
    assert.equal(unlistedResult.status, 1);
    assert.equal(
      unlistedResult.stderr.includes("backup-local: files not listed in manifest: ['operator-note.txt']"),
      true,
      unlistedResult.stderr,
    );
    expectFailure(
      unlistedResult,
      `backup-local: manifest file list verification failed for ${unlisted}`,
      "verify rejects an unlisted file",
    );
    pass("an unlisted file in the backup is refused by the manifest file-list check (exit 1)");

    const missingManifest = copyBackup("missing-manifest");
    rmSync(join(missingManifest, "manifest.json"));
    expectFailure(
      run(["verify", missingManifest]),
      `backup-local: missing manifest.json in ${missingManifest}`,
      "verify rejects a backup without manifest.json",
    );
    const missingManifestSha = copyBackup("missing-manifest-sha256");
    rmSync(join(missingManifestSha, "manifest.sha256"));
    expectFailure(
      run(["verify", missingManifestSha]),
      `backup-local: missing manifest.sha256 in ${missingManifestSha}`,
      "verify rejects a backup without manifest.sha256",
    );
    pass("missing manifest.json or manifest.sha256 is refused with the exact message (exit 1)");

    // -----------------------------------------------------------------------
    // No data loss: neither the source state nor the backup changed, and the
    // successfully restored state still matches the source.
    // -----------------------------------------------------------------------
    category("no data loss");
    assert.equal(treeDigest(state), sourceDigest, "backup/verify/restore must not modify the source state");
    assert.equal(treeDigest(backup), backupDigest, "the original backup must not change");
    assert.equal(treeDigest(portable), backupDigest, "the portable copy must verify as an identical backup");
    assert.deepEqual(d1Facts(d1Path), sourceFacts);
    assert.deepEqual(d1Facts(join(restored, D1_RELATIVE)), sourceFacts);
    assert.deepEqual(r2FactsAt(join(restored, "v3/r2")), sourceR2Facts);
    assert.equal(treeDigest(restored), restoredDigest, "the restored state must not change");
    assert.deepEqual(walkFiles(restored), expectedRestoredFiles);
    pass("source state, backup and restored state are unchanged after all positive and negative steps");

    completed = true;
    console.log(`backup-restore-proof: ${scenarios} scenarios passed`);
  } finally {
    if (!completed || process.env.KEEP === "1") {
      console.error(`kept: ${work}`);
    } else {
      rmSync(work, { recursive: true, force: true });
    }
  }
}

try {
  main();
} catch (error) {
  console.error("FAIL:", error.stack ?? error);
  process.exitCode = 1;
}