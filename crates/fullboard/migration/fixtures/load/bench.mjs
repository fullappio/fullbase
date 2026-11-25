#!/usr/bin/env node
// Local Miniflare benchmark for the Rust Worker candidate.
//
// Unlike `load.mjs`, this harness boots the Worker itself from a built bundle,
// applies the repository migrations to a fresh local D1 state, seeds a
// deterministic dataset (including a 10,000-record collection) and measures
// representative routes at fixed concurrency (default 1, 10, 50). It reports
// p50/p95/p99, completed RPS, error rate, Worker process CPU and the D1 row
// count deltas it caused.
//
// Usage (see docs/load-results.md for the recorded run):
//
//   node crates/fullboard/migration/fixtures/load/bench.mjs \
//     --bundle /tmp/opencode/vcs-build --out /tmp/opencode/loadbench/out
//
// It never rebuilds the Worker, never edits a migration and never calls a
// remote service. The state directory is disposable.

import { createHash } from "node:crypto";
import os from "node:os";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPOSITORY = resolve(HERE, "../../../../..");
const MIGRATIONS = resolve(REPOSITORY, "crates/fullboard/worker/migrations");
const MIGRATION_BINARY = resolve(REPOSITORY, "target/debug/fullboard-migration");

const PROJECT = "perf-bench";
const KEY = "standard_synthetic_perf_bench";
const DATABASE = "load-db";
const COLLECTION = "items";
const BIG_COLLECTION = "items10k";
const BUCKET = "load-files";
const FILE = "bench-file";
const OBJECT_KEY = `${PROJECT}/${BUCKET}/${FILE}`;
const CONSOLE_PROJECT = "console";
const CONSOLE_USER = "bench-console-user";
const CONSOLE_SECRET = "synthetic-bench-console-secret";
const USER = "bench-user";
const USER_EMAIL = "benches@example.com";
const USER_PASSWORD = "bench-password-1";
const SESSION = "bench-session";
const SESSION_SECRET = "synthetic-bench-session-secret";
const FILE_SIZE = 1024 * 1024;
const STAMP = "2026-01-01T00:00:00.000+00:00";
const TAGS = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
const COUNT_TABLES = [
  "platform_data_records",
  "platform_sessions",
  "platform_file_tokens",
  "platform_storage_files",
  "platform_outbox",
  "platform_usage_gauges",
  "platform_notifications",
];

class BenchError extends Error {
  constructor(details) {
    super(Array.isArray(details) ? details.join("\n") : details);
    this.name = "BenchError";
    this.details = Array.isArray(details) ? details : [details];
  }
}

function usage() {
  return `Usage: node bench.mjs [options]

  --bundle DIR          Worker bundle (default ${resolve(REPOSITORY, "crates/fullboard/worker/build")})
  --state DIR           Disposable D1/R2 state (default /tmp/opencode/loadbench/state)
  --out DIR             Result directory (default /tmp/opencode/loadbench/out)
  --migrations DIR      Migration directory (default ${MIGRATIONS})
  --binary PATH         fullboard-migration binary (default ${MIGRATION_BINARY})
  --records N           Records in the large collection (default 10000)
  --small-records N     Records in the small collection (default 100)
  --duration-ms N       Measured window per cell (default 2000)
  --warmup-ms N         Unmeasured warmup per route (default 500)
  --concurrency LIST    Comma-separated levels (default 1,10,50)
  --only LIST           Comma-separated route names (default: all)
  --seed N              Deterministic seed (default 20261124)
  --reuse-state         Reuse an already prepared state (skip migrations and seed)
  --keep-state          Do not delete the state directory on exit
  --prepare-only        Build state and seed, then stop
  --help                Print this text

Routes: health, auth-session, auth-login, records-list-small,
records-list-10k, record-read, record-update, storage-download,
storage-upload, file-token, notifications-list, usage-gauges, realtime.

Exit codes: 0 completed, 1 configuration error, 2 runtime error.`;
}

function integer(value, name, { min = 0, max = Number.MAX_SAFE_INTEGER } = {}) {
  if (!/^\d+$/.test(String(value))) throw new BenchError(`--${name} expects an integer`);
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < min || number > max) {
    throw new BenchError(`--${name} must be between ${min} and ${max}`);
  }
  return number;
}

function list(value, name) {
  const entries = String(value)
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
  if (entries.length === 0) throw new BenchError(`--${name} expects at least one value`);
  return entries;
}

function parseArguments(argv) {
  const options = {
    bundle: resolve(REPOSITORY, "crates/fullboard/worker/build"),
    state: resolve(tmpdir(), "opencode/loadbench/state"),
    out: resolve(tmpdir(), "opencode/loadbench/out"),
    migrations: MIGRATIONS,
    binary: MIGRATION_BINARY,
    records: 10_000,
    smallRecords: 100,
    durationMs: 2_000,
    warmupMs: 500,
    concurrency: [1, 10, 50],
    only: null,
    seed: 20_261_124,
    keepState: false,
    reuseState: false,
    prepareOnly: false,
  };
  const take = (index, inline, name) => {
    if (inline !== undefined) {
      if (inline === "") throw new BenchError(`--${name} requires a value`);
      return { value: inline, next: index };
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith("--")) throw new BenchError(`--${name} requires a value`);
    return { value, next: index + 1 };
  };
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (!argument.startsWith("--")) throw new BenchError(`unexpected argument "${argument}"`);
    const equals = argument.indexOf("=");
    const name = equals === -1 ? argument.slice(2) : argument.slice(2, equals);
    const inline = equals === -1 ? undefined : argument.slice(equals + 1);
    switch (name) {
      case "bundle":
      case "state":
      case "out":
      case "migrations":
      case "binary": {
        const taken = take(index, inline, name);
        options[name] = resolve(process.cwd(), taken.value);
        index = taken.next;
        break;
      }
      case "records": {
        const taken = take(index, inline, name);
        options.records = integer(taken.value, name, { min: 1, max: 200_000 });
        index = taken.next;
        break;
      }
      case "small-records": {
        const taken = take(index, inline, name);
        options.smallRecords = integer(taken.value, name, { min: 1, max: 200_000 });
        index = taken.next;
        break;
      }
      case "duration-ms": {
        const taken = take(index, inline, name);
        options.durationMs = integer(taken.value, name, { min: 250, max: 120_000 });
        index = taken.next;
        break;
      }
      case "warmup-ms": {
        const taken = take(index, inline, name);
        options.warmupMs = integer(taken.value, name, { min: 0, max: 60_000 });
        index = taken.next;
        break;
      }
      case "concurrency": {
        const taken = take(index, inline, name);
        options.concurrency = list(taken.value, name).map((entry) => integer(entry, name, { min: 1, max: 200 }));
        index = taken.next;
        break;
      }
      case "only": {
        const taken = take(index, inline, name);
        options.only = list(taken.value, name);
        index = taken.next;
        break;
      }
      case "seed": {
        const taken = take(index, inline, name);
        options.seed = integer(taken.value, name, { max: 4_294_967_295 });
        index = taken.next;
        break;
      }
      case "keep-state":
        options.keepState = true;
        break;
      case "reuse-state":
        options.reuseState = true;
        break;
      case "prepare-only":
        options.prepareOnly = true;
        break;
      case "help":
        options.help = true;
        break;
      default:
        throw new BenchError(`unknown option --${name}`);
    }
  }
  return options;
}

function fail(details) {
  throw new BenchError(details);
}

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function bundleInfo(directory) {
  const indexPath = resolve(directory, "index.js");
  const wasmPath = resolve(directory, "index_bg.wasm");
  for (const path of [indexPath, wasmPath]) {
    if (!existsSync(path)) fail(`bundle file not found: ${path}`);
  }
  const index = readFileSync(indexPath);
  const wasm = readFileSync(wasmPath);
  return {
    directory,
    index: { path: indexPath, bytes: index.length, sha256: sha256(index), mtime: statSync(indexPath).mtime.toISOString() },
    wasm: { path: wasmPath, bytes: wasm.length, sha256: sha256(wasm), mtime: statSync(wasmPath).mtime.toISOString() },
  };
}

function cpuTicks(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const close = stat.lastIndexOf(")");
    const fields = stat.slice(close + 2).split(" ");
    return { ppid: Number(fields[1]), ticks: Number(fields[11]) + Number(fields[12]) };
  } catch {
    return null;
  }
}

let clockTicksPerSecond = null;
function clockTicks() {
  if (clockTicksPerSecond !== null) return clockTicksPerSecond;
  const result = spawnSync("getconf", ["CLK_TCK"], { encoding: "utf8" });
  clockTicksPerSecond = result.status === 0 ? Number(result.stdout.trim()) || 100 : 100;
  return clockTicksPerSecond;
}

/** CPU of every descendant of this process (the workerd runtime), in ms. */
function workerCpuMs() {
  const entries = readdirSync("/proc").filter((name) => /^\d+$/.test(name));
  const table = new Map();
  for (const name of entries) {
    const stat = cpuTicks(Number(name));
    if (stat) table.set(Number(name), stat);
  }
  let total = 0;
  for (const [pid, stat] of table) {
    let current = stat.ppid;
    let depth = 0;
    while (current > 0 && depth < 16) {
      if (current === process.pid) {
        total += stat.ticks;
        break;
      }
      const parent = table.get(current);
      if (!parent) break;
      current = parent.ppid;
      depth += 1;
    }
  }
  return Math.round((total / clockTicks()) * 1000);
}

function percentile(sorted, fraction) {
  if (sorted.length === 0) return null;
  const rank = Math.ceil(fraction * sorted.length) - 1;
  return sorted[Math.min(sorted.length - 1, Math.max(0, rank))];
}

function round(value, digits = 2) {
  if (value === null || value === undefined || !Number.isFinite(value)) return null;
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}

function summarize(values) {
  if (values.length === 0) return { count: 0, p50: null, p95: null, p99: null, max: null, mean: null };
  const sorted = values.slice().sort((left, right) => left - right);
  const total = sorted.reduce((sum, value) => sum + value, 0);
  return {
    count: sorted.length,
    p50: round(percentile(sorted, 0.5)),
    p95: round(percentile(sorted, 0.95)),
    p99: round(percentile(sorted, 0.99)),
    max: round(sorted[sorted.length - 1]),
    mean: round(total / sorted.length),
  };
}

function readCounts(file) {
  const db = new DatabaseSync(file);
  const counts = {};
  try {
    db.exec("PRAGMA busy_timeout=5000;");
    for (const table of COUNT_TABLES) {
      try {
        counts[table] = db.prepare(`SELECT count(*) AS total FROM ${table}`).get().total;
      } catch {
        counts[table] = null;
      }
    }
  } finally {
    db.close();
  }
  return counts;
}

function countDelta(before, after) {
  const delta = {};
  for (const table of COUNT_TABLES) {
    if (typeof before[table] === "number" && typeof after[table] === "number") {
      delta[table] = after[table] - before[table];
    }
  }
  return delta;
}

function resolveMiniflare() {
  const require = createRequire(resolve(REPOSITORY, "crates/fullboard/worker/package.json"));
  const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
  return { Miniflare, convertV4MiniflareOptions };
}

function miniflareOptions(convert, bundle, state) {
  return convert({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(bundle, "index.js") },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: bundle,
    compatibilityDate: "2026-11-19",
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: state,
    queueProducers: { EVENTS: "loadbench-events" },
    queueConsumers: { "loadbench-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_USAGE_STATS: "enabled",
      _APP_OPENSSL_KEY_V1: "synthetic-loadbench-key",
    },
  });
}

function runImporter(binary, mode, input) {
  const result = spawnSync(binary, [mode], { input, maxBuffer: 1024 * 1024 * 1024 });
  if (result.error) fail(`${mode}: ${result.error.message}`);
  if (result.status !== 0) fail(`${mode} exited ${result.status}: ${result.stderr?.toString("utf8").slice(0, 400)}`);
  return result.stdout.toString("utf8");
}

function pad(value, width) {
  return String(value).padStart(width, "0");
}

function projectRecord(project, key, scopes, label) {
  return {
    $id: project,
    $sequence: String(9000),
    name: `Load benchmark ${label}`,
    apis: { rest: true },
    services: {
      account: true,
      databases: true,
      storage: true,
      messaging: true,
      health: true,
      locale: true,
      notifications: true,
      usage: true,
      realtime: true,
    },
    keys: key ? [{ secret: key, scopes }] : [],
  };
}

function databaseRecord() {
  return {
    projectId: PROJECT,
    database: {
      $id: DATABASE,
      $sequence: "9100",
      $createdAt: STAMP,
      $updatedAt: STAMP,
      name: "Load database",
      description: "",
      enabled: true,
      type: "legacy",
      status: "ready",
    },
  };
}

function collectionRecord(id, label) {
  return {
    projectId: PROJECT,
    collection: {
      $id: id,
      $sequence: id === COLLECTION ? "9200" : "9201",
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: [],
      databaseId: DATABASE,
      name: `Load ${label}`,
      description: "",
      enabled: true,
      documentSecurity: false,
      bytesMax: 65535,
      bytesUsed: 0,
      attributes: [
        { key: "title", type: "string", size: 256, array: false, required: false, status: "available", error: "" },
        { key: "ordinal", type: "integer", array: false, required: false, status: "available", error: "" },
        { key: "tag", type: "string", size: 64, array: false, required: false, status: "available", error: "" },
        { key: "note", type: "string", size: 1024, array: false, required: false, status: "available", error: "" },
      ],
      indexes: [
        {
          $id: "by-ordinal",
          $createdAt: STAMP,
          $updatedAt: STAMP,
          key: "by-ordinal",
          type: "key",
          attributes: ["ordinal"],
          lengths: [],
          orders: ["ASC"],
          status: "available",
          error: "",
          description: "",
        },
      ],
    },
  };
}

function recordDocument(collection, ordinal, seed) {
  return {
    projectId: PROJECT,
    document: {
      $id: `${collection === COLLECTION ? "seed-item" : "seed-big"}-${pad(ordinal, 6)}`,
      $sequence: String(ordinal),
      $databaseId: DATABASE,
      $collectionId: collection,
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: [],
      title: `Seed item ${ordinal}`,
      ordinal,
      tag: TAGS[(seed + ordinal - 1) % TAGS.length],
      note: `synthetic seed record ${ordinal} seed ${seed}`,
    },
  };
}

function messageDocument(ordinal, seed) {
  return {
    projectId: PROJECT,
    message: {
      $id: `load-msg-${pad(ordinal, 6)}`,
      $sequence: String(ordinal),
      $createdAt: STAMP,
      $updatedAt: STAMP,
      providerType: "email",
      status: "sent",
      data: { subject: `Load message ${ordinal}`, content: `Synthetic load message for seed ${seed}` },
      topics: [],
      users: [],
      targets: [],
      deliveredTotal: 0,
    },
  };
}

function storageRecord() {
  return {
    kind: "bucket",
    projectId: PROJECT,
    bucket: {
      $id: BUCKET,
      $sequence: "9300",
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
      name: "Load files",
      description: "",
      enabled: true,
      fileSecurity: false,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      compression: "none",
      encryption: false,
      antivirus: false,
      transformations: true,
      stripMetadata: false,
      totalSize: 0,
    },
  };
}

function jsonl(records) {
  let text = "";
  for (const record of records) text += JSON.stringify(record) + "\n";
  return text;
}

function migrate(sqlite, directory) {
  sqlite.exec("PRAGMA foreign_keys=ON;");
  const failures = [];
  const files = readdirSync(directory).filter((entry) => entry.endsWith(".sql")).sort();
  for (const name of files) {
    try {
      sqlite.exec(readFileSync(resolve(directory, name), "utf8"));
    } catch (error) {
      failures.push({ file: name, error: String(error?.message ?? error) });
    }
  }
  return { files: files.length, failures };
}

function seedSqlite(sqlite, options, binary) {
  const statements = [];
  for (const mode of ["projects", "databases", "collections", "records", "storage", "messaging"]) {
    const input = resolve(options.work, `${mode}.jsonl`);
    statements.push(runImporter(binary, `${mode}-sql`, readFileSync(input)));
  }
  sqlite.exec("BEGIN;");
  for (const statement of statements) sqlite.exec(statement);
  sqlite.exec("COMMIT;");

  const passwordHash = createHash("md5").update(USER_PASSWORD).digest("hex");
  const consoleDigest = createHash("sha256").update(CONSOLE_SECRET).digest("hex");
  const sessionDigest = createHash("sha256").update(SESSION_SECRET).digest("hex");
  const now = Date.now();
  const insert = (sql, ...values) => sqlite.prepare(sql).run(...values);

  // Migration 0001 already seeds the console project; keep its row and policy.
  insert("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)", CONSOLE_PROJECT);
  insert("INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    CONSOLE_PROJECT, "bench-console-team", "Bench Console Team", STAMP, STAMP);
  insert(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
    CONSOLE_PROJECT, CONSOLE_USER, JSON.stringify({ name: "Bench Console User" }),
  );
  insert(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    CONSOLE_PROJECT, "membership-bench-console", "bench-console-team", CONSOLE_USER, '["owner"]', STAMP, STAMP, STAMP, STAMP,
  );
  insert(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    CONSOLE_PROJECT, CONSOLE_USER, "bench-console-session", consoleDigest, now, now + 86_400_000,
  );
  insert(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email,password_hash,password_algorithm,password_options,password_changed_at_ms) VALUES(?,?,1,0,1,'{}',?,?,?,?, '{}',?)",
    PROJECT, USER, JSON.stringify({ name: "Bench User" }), USER_EMAIL, passwordHash, "md5", now,
  );
  insert(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    PROJECT, USER, SESSION, sessionDigest, now, now + 86_400_000,
  );
  insert(
    "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response) " +
      "SELECT ?1,?2,generation,?3,?4,'ready',0,?5 FROM platform_storage_buckets WHERE project_id=?1 AND id=?2",
    PROJECT, BUCKET, FILE, OBJECT_KEY, JSON.stringify({
      $id: FILE,
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: [],
      bucketId: BUCKET,
      name: "bench-file.bin",
      signature: "",
      mimeType: "application/octet-stream",
      sizeOriginal: FILE_SIZE,
      sizeActual: FILE_SIZE,
      encryption: false,
      compression: "none",
      chunksTotal: 1,
      chunksUploaded: 1,
      originalName: "bench-file.bin",
    }),
  );
  const notification = sqlite.prepare(
    "INSERT INTO platform_notifications(id,project_id,channel,resource_type,resource_id,title,body,read,created_at,updated_at) VALUES(?,?,?,?,?,?,?,0,?,?)",
  );
  for (let index = 1; index <= 50; index += 1) {
    notification.run(
      `bench-notification-${pad(index, 3)}`,
      CONSOLE_PROJECT,
      "console",
      "users",
      CONSOLE_USER,
      `Benchmark notification ${index}`,
      `Synthetic notification ${index}`,
      STAMP,
      STAMP,
    );
  }
  const gauge = sqlite.prepare(
    "INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions) VALUES(?,?,?,?,'{}')",
  );
  for (let index = 0; index < 144; index += 1) {
    gauge.run(PROJECT, "network.requests", now - index * 600_000, 1000 + index);
  }
}

function writeWorkloads(options) {
  mkdirSync(options.work, { recursive: true });
  const scopes = [
    "health.read",
    "documents.read",
    "documents.write",
    "files.read",
    "files.write",
    "buckets.read",
    "messages.read",
    "tokens.read",
    "tokens.write",
    "usage.read",
    "sessions.write",
    "account",
  ];
  const files = {
    "projects.jsonl": jsonl([projectRecord(PROJECT, KEY, scopes, "tenant")]),
    "databases.jsonl": jsonl([databaseRecord()]),
    "collections.jsonl": jsonl([
      collectionRecord(COLLECTION, "items"),
      collectionRecord(BIG_COLLECTION, "items 10k"),
    ]),
    "records.jsonl": jsonl([
      ...Array.from({ length: options.smallRecords }, (_, index) => recordDocument(COLLECTION, index + 1, options.seed)),
      ...Array.from({ length: options.records }, (_, index) => recordDocument(BIG_COLLECTION, index + 1, options.seed)),
    ]),
    "storage.jsonl": jsonl([storageRecord()]),
    "messaging.jsonl": jsonl(Array.from({ length: 200 }, (_, index) => messageDocument(index + 1, options.seed))),
  };
  for (const [name, text] of Object.entries(files)) writeFileSync(resolve(options.work, name), text);
}

function existingState(options) {
  const directory = resolve(options.state, "d1/miniflare-D1DatabaseObject");
  if (!existsSync(directory)) fail(`--reuse-state: no state at ${options.state}`);
  const file = readdirSync(directory).find((name) => name.endsWith(".sqlite") && name !== "metadata.sqlite");
  if (!file) fail(`--reuse-state: no D1 database under ${directory}`);
  return { sqlitePath: resolve(directory, file), prepareMs: 0, migration: { files: 0, failures: [] } };
}

async function prepareState(options) {
  if (options.reuseState) return existingState(options);
  const { Miniflare, convertV4MiniflareOptions } = resolveMiniflare();
  rmSync(options.state, { recursive: true, force: true });
  mkdirSync(options.state, { recursive: true });
  writeWorkloads(options);

  let runtime = new Miniflare(miniflareOptions(convertV4MiniflareOptions, options.bundle, options.state));
  const db = await runtime.getD1Database("PLATFORM");
  await db.prepare("SELECT 1").first();
  await runtime.dispose();

  const directory = resolve(options.state, "d1/miniflare-D1DatabaseObject");
  const file = readdirSync(directory).find((name) => name.endsWith(".sqlite") && name !== "metadata.sqlite");
  if (!file) fail(`Miniflare did not create a D1 database under ${directory}`);
  const sqlitePath = resolve(directory, file);

  const sqlite = new DatabaseSync(sqlitePath);
  const started = performance.now();
  let migration;
  try {
    migration = migrate(sqlite, options.migrations);
    for (const failure of migration.failures) {
      process.stderr.write(`  migration failed (skipped): ${failure.file}: ${failure.error}\n`);
    }
    seedSqlite(sqlite, options, options.binary);
  } finally {
    sqlite.close();
  }
  const milliseconds = Math.round(performance.now() - started);
  return { sqlitePath, prepareMs: milliseconds, migration };
}

function apiHeaders(extra = {}) {
  return {
    "x-appwrite-project": PROJECT,
    "x-appwrite-key": KEY,
    accept: "application/json",
    "user-agent": "fullboard-loadbench/1",
    ...extra,
  };
}

function consoleHeaders() {
  return {
    "x-appwrite-project": CONSOLE_PROJECT,
    accept: "application/json",
    "user-agent": "fullboard-loadbench/1",
    cookie: `a_session_console=${Buffer.from(JSON.stringify({ id: CONSOLE_USER, secret: CONSOLE_SECRET })).toString("base64")}`,
  };
}

function benchHeaders() {
  return {
    "x-appwrite-project": PROJECT,
    accept: "application/json",
    "user-agent": "fullboard-loadbench/1",
    cookie: `a_session_${PROJECT}=${Buffer.from(JSON.stringify({ id: USER, secret: SESSION_SECRET })).toString("base64")}`,
  };
}

function documentsPath(collection) {
  const queries = [JSON.stringify({ method: "limit", values: [25] })];
  if (collection === BIG_COLLECTION) queries.push(JSON.stringify({ method: "orderAsc", attribute: "ordinal" }));
  return `/v1/databases/${DATABASE}/collections/${collection}/documents?queries[]=${queries
    .map(encodeURIComponent)
    .join("&queries[]=")}`;
}

const UPLOAD_BYTES = Buffer.alloc(FILE_SIZE, 0x41);

function routeDefinitions(url) {
  const runToken = Date.now().toString(36);
  let loginCounter = 0;
  let uploadCounter = 0;
  const recordId = (index) => `seed-item-${pad((index % 100) + 1, 6)}`;
  return [
    {
      name: "health",
      label: "GET /v1/health",
      request: () => ({ path: "/v1/health", headers: apiHeaders() }),
      tables: [],
    },
    {
      name: "auth-session",
      label: "GET /v1/account (session cookie)",
      request: () => ({ path: "/v1/account", headers: benchHeaders() }),
      tables: ["platform_sessions"],
    },
    {
      name: "auth-login",
      label: "POST /v1/account/sessions/email",
      request: (index) => {
        loginCounter += 1;
        return {
          path: "/v1/account/sessions/email",
          method: "POST",
          headers: apiHeaders({ "content-type": "application/json", "x-forwarded-for": `10.0.${index % 250}.${(loginCounter % 250) + 1}` }),
          body: JSON.stringify({ email: USER_EMAIL, password: USER_PASSWORD }),
        };
      },
      tables: ["platform_sessions"],
    },
    {
      name: "records-list-small",
      label: "GET .../collections/items/documents?limit=25",
      request: () => ({ path: documentsPath(COLLECTION), headers: apiHeaders() }),
      tables: ["platform_data_records"],
    },
    {
      name: "records-list-10k",
      label: "GET .../collections/items10k/documents?limit=25&orderAsc=ordinal",
      request: () => ({ path: documentsPath(BIG_COLLECTION), headers: apiHeaders() }),
      tables: ["platform_data_records"],
    },
    {
      name: "record-read",
      label: "GET .../items/documents/:id",
      request: (index) => ({ path: `/v1/databases/${DATABASE}/collections/${COLLECTION}/documents/${recordId(index)}`, headers: apiHeaders() }),
      tables: ["platform_data_records"],
    },
    {
      name: "record-update",
      label: "PATCH .../items/documents/:id",
      request: (index) => ({
        path: `/v1/databases/${DATABASE}/collections/${COLLECTION}/documents/${recordId(index)}`,
        method: "PATCH",
        headers: apiHeaders({ "content-type": "application/json" }),
        body: JSON.stringify({ data: { note: `bench update ${index}` } }),
      }),
      tables: ["platform_data_records", "platform_outbox"],
    },
    {
      name: "storage-download",
      label: "GET .../files/:id/download (1 MiB)",
      request: () => ({ path: `/v1/storage/buckets/${BUCKET}/files/${FILE}/download`, headers: apiHeaders() }),
      tables: ["platform_storage_files"],
    },
    {
      name: "storage-upload",
      label: "POST .../files (multipart 1 MiB)",
      request: () => {
        uploadCounter += 1;
        const form = new FormData();
        form.set("fileId", `upload-${runToken}-${uploadCounter}`);
        form.set("file", new Blob([UPLOAD_BYTES], { type: "application/octet-stream" }), "bench-upload.bin");
        return { path: `/v1/storage/buckets/${BUCKET}/files`, method: "POST", headers: apiHeaders(), body: form };
      },
      tables: ["platform_storage_files"],
    },
    {
      name: "file-token",
      label: "POST /v1/tokens/buckets/:bucket/files/:file",
      request: () => ({
        path: `/v1/tokens/buckets/${BUCKET}/files/${FILE}`,
        method: "POST",
        headers: apiHeaders({ "content-type": "application/json" }),
        body: "{}",
      }),
      tables: ["platform_file_tokens"],
    },
    {
      name: "notifications-list",
      label: "GET /v1/notifications?limit=25 (console session)",
      request: () => ({
        path: `/v1/notifications?queries[]=${encodeURIComponent(JSON.stringify({ method: "limit", values: [25] }))}`,
        headers: consoleHeaders(),
      }),
      tables: ["platform_notifications"],
    },
    {
      name: "usage-gauges",
      label: "GET /v1/usage/gauges?metrics[]=network.requests&range=24h",
      request: () => ({
        path: "/v1/usage/gauges?metrics[]=network.requests&range=24h",
        headers: apiHeaders(),
      }),
      tables: ["platform_usage_gauges"],
    },
    {
      name: "realtime",
      label: "WS /v1/realtime (connected frame)",
      websocket: true,
      path: `${url.replace(/^http/, "ws")}/v1/realtime?project=${PROJECT}`,
      tables: [],
    },
  ];
}

async function httpOnce(baseUrl, route, index, timeoutMs) {
  const started = performance.now();
  let status = 0;
  let bytes = 0;
  let error = null;
  let errorBody = null;
  try {
    const request = route.request(index);
    const response = await fetch(new URL(request.path, baseUrl), {
      method: request.method ?? "GET",
      headers: request.headers,
      body: request.body,
      signal: AbortSignal.timeout(timeoutMs),
    });
    status = response.status;
    const buffer = await response.arrayBuffer();
    bytes = buffer.byteLength;
    if (status >= 400) errorBody = Buffer.from(buffer).toString("utf8").slice(0, 300);
  } catch (caught) {
    error = caught?.name === "TimeoutError" || caught?.name === "AbortError" ? "timeout" : "network";
  }
  return { status, bytes, ms: performance.now() - started, error, errorBody };
}

function websocketOnce(route, timeoutMs) {
  return new Promise((resolvePromise) => {
    const started = performance.now();
    let settled = false;
    let socket = null;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        socket?.close(1000);
      } catch {
        // already closed
      }
      resolvePromise({ ...result, ms: performance.now() - started });
    };
    const timer = setTimeout(() => finish({ status: 0, bytes: 0, error: "timeout", errorBody: null }), timeoutMs);
    try {
      socket = new WebSocket(route.path);
      socket.addEventListener("message", (event) => {
        const text = typeof event.data === "string" ? event.data : "";
        if (text.includes('"type":"connected"')) finish({ status: 101, bytes: text.length, error: null, errorBody: null });
      });
      socket.addEventListener("error", () => finish({ status: 0, bytes: 0, error: "network", errorBody: null }));
      socket.addEventListener("close", (event) => {
        if (!settled) finish({ status: 0, bytes: 0, error: `closed:${event.code}`, errorBody: null });
      });
    } catch (caught) {
      finish({ status: 0, bytes: 0, error: caught?.name ?? "network", errorBody: null });
    }
  });
}

async function runCell(baseUrl, route, concurrency, durationMs, timeoutMs) {
  const latencies = [];
  const statuses = {};
  let attempted = 0;
  let success = 0;
  let errors = 0;
  let bytes = 0;
  let firstError = null;
  let handlerIndex = 0;
  const deadline = performance.now() + durationMs;
  const started = performance.now();
  const workerBefore = workerCpuMs();
  const harnessBefore = process.cpuUsage();
  const run = async () => {
    while (performance.now() < deadline) {
      const index = handlerIndex;
      handlerIndex += 1;
      const result = route.websocket
        ? await websocketOnce(route, timeoutMs)
        : await httpOnce(baseUrl, route, index, timeoutMs);
      attempted += 1;
      const key = result.status > 0 ? String(result.status) : "network";
      statuses[key] = (statuses[key] ?? 0) + 1;
      const accepted = result.status === 101 || (result.status >= 200 && result.status < 300);
      if (result.error || !accepted) {
        errors += 1;
        if (!firstError) firstError = { status: result.status, error: result.error, body: result.errorBody };
      } else {
        success += 1;
        latencies.push(result.ms);
        bytes += result.bytes;
      }
    }
  };
  await Promise.all(Array.from({ length: concurrency }, run));
  const seconds = (performance.now() - started) / 1000;
  const workerCpu = workerCpuMs() - workerBefore;
  const harnessUsage = process.cpuUsage(harnessBefore);
  const harnessCpu = Math.round((harnessUsage.user + harnessUsage.system) / 1000);
  return {
    concurrency,
    seconds: round(seconds, 3),
    attempted,
    success,
    errors,
    statuses,
    rps: round(attempted / seconds, 2),
    successRps: round(success / seconds, 2),
    latencyMs: summarize(latencies),
    bytes,
    workerCpuMs: workerCpu,
    harnessCpuMs: harnessCpu,
    workerCpuMsPerRequest: attempted > 0 ? round(workerCpu / attempted, 3) : null,
    firstError,
  };
}

async function warmup(baseUrl, route, durationMs) {
  if (durationMs <= 0) return null;
  return runCell(baseUrl, route, 1, durationMs, 30_000);
}

function markdown(summary) {
  const lines = [];
  lines.push(`# Local Miniflare benchmark — ${summary.startedAt}`);
  lines.push("");
  lines.push("| Route | Concurrency | Requests | 2xx | Errors | RPS | p50 ms | p95 ms | p99 ms | max ms | Worker CPU ms/req |");
  lines.push("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
  for (const route of summary.routes) {
    if (route.skipped) {
      lines.push(`| ${route.name} | - | - | - | - | - | - | - | - | - | not run: ${route.reason} |`);
      continue;
    }
    for (const cell of route.cells) {
      lines.push(
        `| ${route.name} | ${cell.concurrency} | ${cell.attempted} | ${cell.success} | ${cell.errors} | ${cell.rps} | ${cell.latencyMs.p50 ?? "-"} | ${cell.latencyMs.p95 ?? "-"} | ${cell.latencyMs.p99 ?? "-"} | ${cell.latencyMs.max ?? "-"} | ${cell.workerCpuMsPerRequest ?? "-"} |`,
      );
    }
  }
  return lines.join("\n");
}

async function main() {
  const options = parseArguments(process.argv.slice(2));
  if (options.help) {
    process.stdout.write(usage() + "\n");
    return 0;
  }
  if (!existsSync(options.bundle)) fail(`bundle not found: ${options.bundle} (do not rebuild; pass --bundle)`);
  if (!existsSync(options.binary)) fail(`migration binary not found: ${options.binary}`);
  if (!existsSync(options.migrations)) fail(`migrations not found: ${options.migrations}`);
  mkdirSync(options.out, { recursive: true });
  options.work = join(options.out, "workloads");

  process.__loadAtStart = readFileSync("/proc/loadavg", "utf8").trim();
  const bundle = bundleInfo(options.bundle);
  process.stderr.write(
    `bundle ${bundle.directory}\n  index.js ${bundle.index.sha256}\n  index_bg.wasm ${bundle.wasm.sha256}\n`,
  );
  process.stderr.write("preparing state (migrations + seed)...\n");
  const state = await prepareState(options);
  process.stderr.write(`state prepared in ${state.prepareMs} ms: ${state.sqlitePath}\n`);
  const initialCounts = readCounts(state.sqlitePath);
  process.stderr.write(`rows: ${JSON.stringify(initialCounts)}\n`);
  if (options.prepareOnly) {
    writeFileSync(
      resolve(options.out, "prepare.json"),
      JSON.stringify({ bundle, state, initialCounts, options }, null, 2) + "\n",
    );
    return 0;
  }

  const { Miniflare, convertV4MiniflareOptions } = resolveMiniflare();
  const runtime = new Miniflare(miniflareOptions(convertV4MiniflareOptions, options.bundle, options.state));
  const ready = await runtime.ready;
  const baseUrl = ready.origin;
  const routes = routeDefinitions(ready.origin);
  const selected = options.only ? routes.filter((route) => options.only.includes(route.name)) : routes;
  if (selected.length === 0) fail(`no route matched --only ${options.only?.join(",")}`);

  const bucket = await runtime.getR2Bucket("FILES");
  await bucket.put(OBJECT_KEY, UPLOAD_BYTES, { httpMetadata: { contentType: "application/octet-stream" } });

  const startedAt = new Date().toISOString();
  const results = [];
  try {
    for (const route of selected) {
      process.stderr.write(`route ${route.name}\n`);
      const preflight = route.websocket
        ? await websocketOnce(route, 15_000)
        : await httpOnce(baseUrl, route, 0, 15_000);
      process.stderr.write(`  preflight ${preflight.status}${preflight.error ? ` ${preflight.error}` : ""}\n`);
      if (preflight.error || preflight.status >= 400) {
        const reason = preflight.error ? `network ${preflight.error}` : `HTTP ${preflight.status}`;
        process.stderr.write(`  unavailable (${reason}): ${preflight.errorBody?.slice(0, 160) ?? ""}\n`);
        results.push({
          name: route.name,
          label: route.label,
          skipped: true,
          reason,
          firstError: { status: preflight.status, error: preflight.error, body: preflight.errorBody },
          warmup: null,
          cells: [],
        });
        continue;
      }
      const warm = await warmup(baseUrl, route, options.warmupMs);
      if (warm && warm.success === 0) {
        process.stderr.write(`  warmup failed: ${JSON.stringify(warm.firstError)}\n`);
      }
      const cells = [];
      for (const concurrency of options.concurrency) {
        const before = readCounts(state.sqlitePath);
        const cell = await runCell(baseUrl, route, concurrency, options.durationMs, 30_000);
        const after = readCounts(state.sqlitePath);
        const result = {
          ...cell,
          requestBytes: cell.bytes,
          counts: after,
          rowDelta: countDelta(before, after),
        };
        cells.push(result);
        process.stderr.write(
          `  c=${String(concurrency).padStart(2)} ${cell.attempted} req ${cell.rps} rps p95 ${cell.latencyMs.p95} ms errors ${cell.errors}` +
            `${cell.firstError ? ` first=${JSON.stringify(cell.firstError)}` : ""}\n`,
        );
      }
      results.push({ name: route.name, label: route.label, preflight: preflight.status, warmup: warm, cells });
    }
  } finally {
    await runtime.dispose();
    if (!options.keepState) rmSync(options.state, { recursive: true, force: true });
  }

  const summary = {
    version: 1,
    startedAt,
    hostAtStart: {
      loadAverage: process.__loadAtStart,
      node: process.version,
      cpus: process.availableParallelism?.() ?? null,
      cpuModel: os.cpus()[0]?.model ?? null,
      memoryTotalBytes: os.totalmem(),
    },
    finishedAt: new Date().toISOString(),
    bundle,
    migrations: {
      directory: options.migrations,
      files: state.migration.files,
      failed: state.migration.failures,
    },
    seed: {
      seed: options.seed,
      records: options.records,
      smallRecords: options.smallRecords,
      messages: 200,
      notifications: 50,
      usageGauges: 144,
      fileBytes: FILE_SIZE,
      projects: [PROJECT, CONSOLE_PROJECT],
    },
    bounds: {
      durationMs: options.durationMs,
      warmupMs: options.warmupMs,
      concurrency: options.concurrency,
      timeoutMs: 30_000,
    },
    environment: {
      node: process.version,
      platform: process.platform,
      arch: process.arch,
      cpus: process.availableParallelism?.() ?? null,
      loadAverage: readFileSync("/proc/loadavg", "utf8").trim(),
      memoryTotalBytes: Number(/^MemTotal:\s+(\d+)/m.exec(readFileSync("/proc/meminfo", "utf8"))?.[1] ?? 0) * 1024,
      statePrepareMs: state.prepareMs,
      sqlitePath: state.sqlitePath,
    },
    initialCounts,
    routes: results,
  };
  writeFileSync(resolve(options.out, "summary.json"), JSON.stringify(summary, null, 2) + "\n");
  writeFileSync(resolve(options.out, "table.md"), markdown(summary) + "\n");
  process.stdout.write(JSON.stringify({ out: options.out, bundle: bundle.wasm.sha256, routes: results.length }) + "\n");
  return 0;
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((error) => {
    if (error instanceof BenchError) {
      process.stderr.write(`bench error:\n- ${error.details.join("\n- ")}\n`);
      process.exitCode = 1;
    } else {
      process.stderr.write(`unexpected error: ${error?.stack ?? error}\n`);
      process.exitCode = 2;
    }
  });