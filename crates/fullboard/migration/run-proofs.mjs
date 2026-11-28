#!/usr/bin/env node
//
// One runner for every proof artifact under
// `crates/fullboard/migration/fixtures/`.
//
// It discovers the `*-proof.mjs` and `*.sql` fixtures, classifies each one,
// runs what can run without a Worker bundle, applies the Worker migrations with
// the pinned Wrangler for the proofs that read a migrated D1 state, and writes
// a single `proof-report.json` plus `proof-report.md`.
//
// Usage:
//   node crates/fullboard/migration/run-proofs.mjs --list
//   node crates/fullboard/migration/run-proofs.mjs --dry-run
//   node crates/fullboard/migration/run-proofs.mjs                 # bundle-free subsset
//   node crates/fullboard/migration/run-proofs.mjs --bundle crates/fullboard/worker/build
//
// Options:
//   --bundle DIR            Fresh Worker build directory (index.js + index_bg.wasm).
//                           Without it, proofs that need the bundle are skipped.
//   --state DIR             Parent directory for per-proof D1 state. Defaults to a
//                           temporary directory that is removed after the run.
//   --only PATTERN          Run only fixtures matching PATTERN. Repeatable and
//                           comma-separated. A pattern without `*`/`?` is a
//                           substring match against the filename or its stem.
//   --list                  Print the classified inventory. Runs nothing.
//   --dry-run               Print the execution plan. Runs nothing.
//   --jobs N                Parallel workers (default 1). Only bundle-free proofs
//                           are parallelised; bundle proofs are always serial.
//   --check-sql             Execute SQL proofs against a fresh node:sqlite schema
//                           built from every Worker migration. Expected values
//                           still need a human; only syntax/schema errors fail.
//   --timeout SECONDS       Per-proof timeout (default 300; some proofs use more).
//   --migration-timeout S   Wrangler migration timeout (default 900).
//   --out DIR               Report directory (default <repo>/.proof-runner).
//   --keep-state            Keep the temporary state directory after the run.
//   -h, --help              Print this help.
//
// Environment:
//   FULLBOARD_MIGRATION_BIN Path to fullboard-migration. Defaults to
//                           <repo>/target/debug/fullboard-migration.
//
// Exit status: 0 when every executed proof passed, 1 when a proof failed, 2 for
// usage or prerequisite errors. Manual proofs and skipped proofs never fail the
// run by themselves.

import { spawn, spawnSync } from "node:child_process";
import { createWriteStream } from "node:fs";
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { finished } from "node:stream/promises";
import { fileURLToPath } from "node:url";

import { splitStatements } from "./fixtures/worker-harness.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(HERE, "../../..");
const FIXTURES = join(HERE, "fixtures");
const WORKER = join(REPO, "crates/fullboard/worker");
const MIGRATIONS = join(WORKER, "migrations");
const WRANGLER = join(WORKER, "node_modules/.bin/wrangler");
const WRANGLER_CONFIG = join(WORKER, "wrangler.toml");
const WRANGLER_PACKAGE = join(WORKER, "package.json");
const BINARY = resolve(process.env.FULLBOARD_MIGRATION_BIN ?? join(REPO, "target/debug/fullboard-migration"));
const DATABASE = "fullboard-platform-local";
const DEFAULT_TIMEOUT_SEC = 300;
const DEFAULT_MIGRATION_TIMEOUT_SEC = 900;
const MAX_TAIL = 64 * 1024;

const CLASS_ORDER = ["bundle-free", "binary", "bundle", "manual"];
const STATUS_ORDER = [
  "passed",
  "failed",
  "static-pass",
  "static-fail",
  "planned",
  "planned-static",
  "skipped",
  "manual",
  "not-selected",
];

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------
//
// `class` is the primary bucket:
//   - bundle-free: runs with Node alone (some need a cargo build output)
//   - binary:      runs without the bundle but needs fullboard-migration
//   - bundle:      needs a Worker bundle; `state` says how D1 is prepared
//   - manual:      no automated invocation (campaign state, reference output)
//
// `state`:
//   - none:    the proof uses an in-memory database
//   - self:    the proof creates/migrates `<state>` itself
//   - wrangler: the runner applies migrations, then passes `<state>/v3`
//   - manual:  no state contract
//
// `args` tokens are resolved by buildArgv():
//   bundle, state, stateV3, binary, worker, migrations, wrangler, config.
const MJS_META = new Map();

function define(names, meta) {
  for (const name of names) {
    if (MJS_META.has(name)) throw new Error(`duplicate proof mapping: ${name}`);
    MJS_META.set(name, meta);
  }
}

// Node only, in-memory or temporary state created by the proof itself.
define(
  [
    "alerts-proof",
    "backup-restore-proof",
    "cleanup-indexes-proof",
    "database-bulk-concurrency-proof",
    "migrations-replay-proof",
    "outbox-autoincrement-proof",
    "record-search-index-proof",
    "relation-integrity-proof",
    "retention-proof",
    "sql-index-proof",
  ],
  { class: "bundle-free", state: "none", args: [] },
);

// Node only, but reads the `cargo check -p fullboard-worker` output.
define(["config-coverage-proof"], {
  class: "bundle-free",
  state: "none",
  args: [],
  needs: ["cargo-build"],
  note: "Reads the newest target/*/build/fullboard-worker-*/out generated by a Worker build.",
});

// Bundle-free, but needs the Rust importer binary.
define(
  [
    "auth-secrets-proof",
    "database-import-merge-proof",
    "importers-proof",
    "media-objects-proof",
    "messaging-target-sequence-proof",
    "project-transfers-proof",
    "services-proof",
    "users-alerts-unsubscribed-proof",
  ],
  { class: "binary", state: "none", args: ["binary"] },
);
define(["record-relations-proof"], {
  class: "binary",
  state: "none",
  args: ["binary", "migrations"],
});

// Bundle proofs that migrate their own fresh state.
define(
  [
    "abuse-proof",
    "abuse-writes-proof",
    "account-keys-proof",
    "access-proof",
    "console-admin-access-proof",
    "console-redirects-proof",
    "console-admin-proof",
    "console-key-proof",
    "cors-proof",
    "http-hardening-proof",
    "impersonation-proof",
    "jwt-jwks-proof",
    "messaging-delivery-hardening-proof",
    "messaging-providers-proof",
    "mock-routes-proof",
    "mock-service-proof",
    "origin-proof",
    "permissions-proof",
    "project-smtp-proof",
    "project-list-query-proof",
    "project-metadata-proof",
    "project-platform-proof",
    "project-routes-proof",
    "presences-mqtt-proof",
    "project-store-proof",
    "project-store-routing-proof",
    "project-store-migration-proof",
    "project-store-replica-proof",
    "security-headers-proof",
    "users-admin-proof",
    "vcs-proof",
    "worker-delivery-proof",
    "worker-scheduler-proof",
  ],
  { class: "bundle", state: "self", args: ["bundle", "state"] },
);
define(["catalog-schema-proof", "project-scoped-ids-proof", "vectorsdb-proof"], {
  class: "bundle",
  state: "self",
  args: ["bundle", "state", "migrations"],
});
define(["compute-deployment-index-proof"], {
  class: "bundle",
  state: "self",
  args: ["worker", "bundle", "state"],
});

// These boot the Worker source tree (entry.mjs + build/) instead of a bundle
// directory and replay the migrations themselves.
define(["compute-models-proof", "compute-runtime-proof", "jobs-events-proof"], {
  class: "bundle-free",
  state: "self",
  args: ["worker", "state"],
  needs: ["worker-build"],
});

// Bundle proofs that import a generated project through the Rust binary and
// then migrate their own state.
define(
  [
    "account-auth-proof",
    "account-flow-proof",
    "passkey-device-proof",
    "realtime-edges-proof",
    "session-lifecycle-proof",
    "session-refresh-proof",
  ],
  {
    class: "bundle",
    state: "self",
    args: ["bundle", "state", "binary"],
    timeoutSec: 600,
  },
);

// Bundle only, in-memory database.
define(["account-router-proof"], { class: "bundle", state: "none", args: ["bundle"] });

// Bundle proofs that read a state pre-migrated by the runner.
define(
  [
    "adversarial-query-proof",
    "adversarial-storage-proof",
    "avatars-proof",
    "database-aggregate-vector-proof",
    "database-pagination-proof",
    "database-query-operators-proof",
    "database-relation-integrity-proof",
    "database-relation-join-proof",
    "database-transaction-lifecycle-proof",
    "embeddings-proof",
    "graphql-proof",
    "health-proof",
    "http-core-proof",
    "messaging-dispatch-proof",
    "notifications-producer-proof",
    "notifications-usage-proof",
    "object-keys-proof",
    "reviews-engine-proof",
    "reviews-proof",
    "runtimes-proof",
    "s3-gateway-proof",
    "static-sites-proof",
    "storage-acl-proof",
    "storage-compression-proof",
    "storage-encryption-proof",
    "storage-pagination-proof",
    "storage-tokens-proof",
    "storage-routes-proof",
    "storage-upload-policy-proof",
    "teams-lifecycle-proof",
    "videos-api-proof",
    "webhooks-delivery-proof",
    "webhooks-proof",
  ],
  { class: "bundle", state: "wrangler", args: ["bundle", "stateV3"] },
);

// Bundle only, in-memory database.
define(["migrations-api-proof"], { class: "bundle", state: "none", args: ["bundle"] });

// Not automated here.
define(["compute-execution-proof"], {
  class: "manual",
  state: "manual",
  args: [],
  needs: ["worker-build"],
  note:
    "Needs the Worker source and build tree (entry.mjs, build/index.js, build/worker/shim.mjs). Its local statement splitter currently aborts on 0140 with `near \"DO\"`; run it explicitly after fixing that proof.",
});
define(["operations-proof"], {
  class: "manual",
  state: "manual",
  args: [],
  needs: ["migration-binary", "wrangler"],
  note:
    "Creates its own throwaway Wrangler state and exercises the operational CLI; it runs for several minutes and was blocked by contention in the last validation.",
});

const SELF_CONTAINED_SQL = new Set(["project-platform-proof.sql"]);

function sqlKind(name) {
  if (name.endsWith("-state.sql")) return "state-seed";
  if (name.endsWith("evidence.sql")) return "evidence";
  if (name === "operations-schema.sql") return "schema-input";
  return "sql-proof";
}

function inferMeta(stem, source) {
  const header = source.split("\n").slice(0, 40).join("\n");
  const destructure = source.match(/const\s*\[([^\]]*)\]\s*=\s*process\.argv\.slice\(2\)/);
  const names = destructure
    ? destructure[1]
        .split(",")
        .map((name) => name.trim())
        .filter(Boolean)
    : [];
  const hasBundle = names.some((name) => /bundle/i.test(name)) || /<worker bundle/i.test(header);
  const hasBinary =
    names.some((name) => /importer|binary|runner/i.test(name)) || /migration binary/i.test(header);
  const selfMigrates =
    /\bawait\s+migrate\s*\(/.test(source) ||
    /\bmigrate\s*\(\s*db\b/.test(source) ||
    /\bapplyMigrations\s*\(/.test(source) ||
    /\bmigrationsDirectory\b/.test(source);

  if (hasBundle) {
    const args = ["bundle", "state"];
    if (names.some((name) => /workerDirectory|workerDir/i.test(name))) args.unshift("worker");
    if (hasBinary) args.push("binary");
    return {
      class: "bundle",
      state: selfMigrates ? "self" : "wrangler",
      args,
      inferred: true,
      note: "No explicit mapping; inferred from argv destructuring and migration use.",
    };
  }
  if (hasBinary) {
    return {
      class: "binary",
      state: "none",
      args: ["binary"],
      inferred: true,
      note: "No explicit mapping; inferred from the importer/binary argument.",
    };
  }
  if (names.length === 0) {
    return {
      class: "bundle-free",
      state: "none",
      args: [],
      inferred: true,
      note: "No explicit mapping; inferred from the absence of process.argv inputs.",
    };
  }
  return {
    class: "manual",
    state: "manual",
    args: [],
    inferred: true,
    note: `No explicit mapping and unrecognised argv [${names.join(", ")}]; add it to MJS_META.`,
  };
}

function discover() {
  const entries = [];
  for (const name of readdirSync(FIXTURES).sort()) {
    if (name.startsWith(".")) continue;
    if (name.endsWith("-proof.mjs")) {
      if (name.startsWith("tmp-")) continue;
      const stem = name.slice(0, -".mjs".length);
      const meta = MJS_META.get(stem) ?? inferMeta(stem, readFileSync(join(FIXTURES, name), "utf8"));
      entries.push({
        name,
        stem,
        kind: "mjs",
        path: join(FIXTURES, name),
        ...meta,
        requires: requiresFor(meta),
      });
      continue;
    }
    if (name.endsWith(".sql")) {
      const kind = sqlKind(name);
      const notes = {
        "sql-proof":
          "Manual: expected values are comments and need a campaign/reference state; use --check-sql for a schema-only execution.",
        evidence: "Manual: campaign evidence is not produced by this runner.",
        "state-seed": "Input state for a campaign, not an executable proof.",
        "schema-input": "Schema input for operations-proof.mjs, not a proof.",
      };
      entries.push({
        name,
        stem: name.slice(0, -".sql".length),
        kind: "sql",
        sqlKind: kind,
        path: join(FIXTURES, name),
        class: "manual",
        state: "manual",
        args: [],
        requires: kind === "sql-proof" || kind === "evidence" ? ["reference-state"] : ["manual"],
        note: notes[kind],
      });
    }
  }
  return entries;
}

function requiresFor(meta) {
  const requires = new Set(["node"]);
  if (meta.args.includes("bundle")) requires.add("bundle");
  if (meta.args.includes("binary")) requires.add("migration-binary");
  if (meta.state === "wrangler" || meta.args.includes("wrangler")) requires.add("wrangler");
  for (const need of meta.needs ?? []) requires.add(need);
  if (meta.class === "manual") requires.add("manual");
  return [...requires];
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

function usage() {
  const text = readFileSync(fileURLToPath(import.meta.url), "utf8");
  const lines = text.split("\n");
  const start = lines.findIndex((line) => line === "// Usage:");
  const end = lines.findIndex((line, index) => index > start && line === "// Exit status: 0 when every executed proof passed, 1 when a proof failed, 2 for");
  process.stdout.write(lines.slice(start, end).map((line) => line.replace(/^\/\/ ?/, "")).join("\n") + "\n");
}

function fail(message) {
  process.stderr.write(`error: ${message}\n`);
  process.exit(2);
}

function parseArgs(argv) {
  const options = {
    bundle: null,
    state: null,
    out: join(REPO, ".proof-runner"),
    only: [],
    list: false,
    dryRun: false,
    jobs: 1,
    checkSql: false,
    timeoutSec: null,
    migrationTimeoutSec: DEFAULT_MIGRATION_TIMEOUT_SEC,
    keepState: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    const value = (name, inline) => {
      if (inline !== undefined) return inline;
      if (index + 1 >= argv.length) fail(`${name} needs a value`);
      index += 1;
      return argv[index];
    };
    if (argument === "-h" || argument === "--help") {
      usage();
      process.exit(0);
    } else if (argument === "--list") {
      options.list = true;
    } else if (argument === "--dry-run") {
      options.dryRun = true;
    } else if (argument === "--check-sql") {
      options.checkSql = true;
    } else if (argument === "--keep-state") {
      options.keepState = true;
    } else if (argument === "--bundle" || argument.startsWith("--bundle=")) {
      options.bundle = value("--bundle", argument.startsWith("--bundle=") ? argument.slice(9) : undefined);
    } else if (argument === "--state" || argument.startsWith("--state=")) {
      options.state = value("--state", argument.startsWith("--state=") ? argument.slice(8) : undefined);
    } else if (argument === "--out" || argument.startsWith("--out=")) {
      options.out = value("--out", argument.startsWith("--out=") ? argument.slice(6) : undefined);
    } else if (argument === "--only" || argument.startsWith("--only=")) {
      const raw = value("--only", argument.startsWith("--only=") ? argument.slice(7) : undefined);
      options.only.push(
        ...raw
          .split(",")
          .map((pattern) => pattern.trim())
          .filter(Boolean),
      );
    } else if (argument === "--jobs" || argument.startsWith("--jobs=")) {
      const raw = value("--jobs", argument.startsWith("--jobs=") ? argument.slice(7) : undefined);
      const jobs = Number.parseInt(raw, 10);
      if (!Number.isInteger(jobs) || jobs < 1) fail(`--jobs must be a positive integer, got ${raw}`);
      options.jobs = jobs;
    } else if (argument === "--timeout" || argument.startsWith("--timeout=")) {
      const raw = value("--timeout", argument.startsWith("--timeout=") ? argument.slice(10) : undefined);
      const seconds = Number.parseInt(raw, 10);
      if (!Number.isInteger(seconds) || seconds < 1) fail(`--timeout must be a positive integer, got ${raw}`);
      options.timeoutSec = seconds;
    } else if (argument === "--migration-timeout" || argument.startsWith("--migration-timeout=")) {
      const raw = value(
        "--migration-timeout",
        argument.startsWith("--migration-timeout=") ? argument.slice(20) : undefined,
      );
      const seconds = Number.parseInt(raw, 10);
      if (!Number.isInteger(seconds) || seconds < 1) {
        fail(`--migration-timeout must be a positive integer, got ${raw}`);
      }
      options.migrationTimeoutSec = seconds;
    } else if (argument.startsWith("--")) {
      fail(`unknown option: ${argument}`);
    } else {
      fail(`unexpected argument: ${argument}`);
    }
  }
  return options;
}

function matchesPattern(pattern, entry) {
  const target = entry.name.toLowerCase();
  const stem = entry.stem.toLowerCase();
  const wanted = pattern.toLowerCase();
  if (wanted.includes("*") || wanted.includes("?")) {
    const expression = new RegExp(
      "^" +
        wanted
          .split("")
          .map((character) => {
            if (character === "*") return ".*";
            if (character === "?") return ".";
            return character.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
          })
          .join("") +
        "$",
    );
    return expression.test(target) || expression.test(stem);
  }
  return target.includes(wanted) || stem.includes(wanted);
}

function selectEntries(entries, patterns) {
  if (patterns.length === 0) return entries.map((entry) => ({ ...entry, selected: true }));
  const selected = entries
    .filter((entry) => patterns.some((pattern) => matchesPattern(pattern, entry)))
    .map((entry) => ({ ...entry, selected: true }));
  if (selected.length === 0) fail(`no fixture matches --only ${patterns.join(", ")} (use --list)`);
  return entries.map((entry) => ({
    ...entry,
    selected: selected.some((candidate) => candidate.name === entry.name),
  }));
}

// ---------------------------------------------------------------------------
// Prerequisites and command construction
// ---------------------------------------------------------------------------

function isFile(path) {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}

function isDirectory(path) {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

function hasWorkerBuild() {
  return ["entry.mjs", "build/index.js", "build/worker/shim.mjs"].every((name) => isFile(join(WORKER, name)));
}

function resolveBuildOut() {
  const candidates = [];
  for (const profile of ["debug", "release"]) {
    const base = join(REPO, "target", profile, "build");
    if (!isDirectory(base)) continue;
    for (const entry of readdirSync(base)) {
      if (!entry.startsWith("fullboard-worker-")) continue;
      const marker = join(base, entry, "out", "compute-events.json");
      if (isFile(marker)) candidates.push({ path: join(base, entry, "out"), mtime: statSync(marker).mtimeMs });
    }
  }
  candidates.sort((left, right) => right.mtime - left.mtime);
  return candidates[0]?.path ?? null;
}

function wranglerVersion() {
  if (!isFile(WRANGLER)) return null;
  const result = spawnSync(WRANGLER, ["--version"], {
    cwd: WORKER,
    encoding: "utf8",
    env: proofEnv(),
    timeout: 30_000,
  });
  return result.status === 0 ? (result.stdout.split("\n")[0] ?? "").trim() : null;
}

function pinnedWrangler() {
  try {
    const pkg = JSON.parse(readFileSync(WRANGLER_PACKAGE, "utf8"));
    return pkg.devDependencies?.wrangler ?? pkg.dependencies?.wrangler ?? null;
  } catch {
    return null;
  }
}

function proofEnv(extra = {}) {
  return {
    ...process.env,
    CI: "1",
    NO_COLOR: "1",
    WRANGLER_SEND_METRICS: "false",
    CLOUDFLARE_API_TOKEN: "",
    CLOUDFLARE_API_KEY: "",
    CLOUDFLARE_EMAIL: "",
    CLOUDFLARE_ACCOUNT_ID: "",
    ...extra,
  };
}

function buildArgv(entry, paths) {
  const replacements = {
    bundle: paths.bundle,
    state: paths.state,
    stateV3: paths.state ? join(paths.state, "v3") : undefined,
    binary: paths.binary,
    worker: WORKER,
    migrations: MIGRATIONS,
    wrangler: WRANGLER,
    config: WRANGLER_CONFIG,
  };
  const argv = [];
  for (const token of entry.args ?? []) {
    const replacement = replacements[token];
    if (replacement === undefined) continue;
    argv.push(replacement);
  }
  return [entry.path, ...argv];
}

function manualHint(entry, placeholders = {}) {
  const state = placeholders.state ?? "<state>";
  if (entry.kind === "sql") {
    if (entry.sqlKind === "state-seed") return "<state seed; see the campaign documentation>";
    if (entry.sqlKind === "schema-input") return "input for operations-proof.mjs; not a proof";
    if (entry.name === "project-platform-proof.sql") {
      return "sqlite3 :memory: < crates/fullboard/migration/fixtures/project-platform-proof.sql";
    }
    return (
      "cd crates/fullboard/worker && " +
      `CI=1 ./node_modules/.bin/wrangler d1 execute ${DATABASE} --local --persist-to ${state} ` +
      `--file ../migration/fixtures/${entry.name}`
    );
  }
  if (entry.stem === "compute-execution-proof") {
    return `node crates/fullboard/migration/fixtures/compute-execution-proof.mjs crates/fullboard/worker ${state}`;
  }
  if (entry.stem === "operations-proof") {
    return (
      "node crates/fullboard/migration/fixtures/operations-proof.mjs " +
      `target/debug/fullboard-migration crates/fullboard/worker/node_modules/.bin/wrangler crates/fullboard/worker/wrangler.toml`
    );
  }
  return entry.note ?? "manual";
}

function quoteArgument(argument) {
  if (/^[A-Za-z0-9_./:=@+-]+$/.test(argument)) return argument;
  return JSON.stringify(argument);
}

function formatCommand(argv, cwd = REPO) {
  const command = argv.map(quoteArgument).join(" ");
  return cwd === REPO ? command : `(cd ${relative(REPO, cwd) || "."} && ${command})`;
}

function migrationCommand(state) {
  return (
    `(cd crates/fullboard/worker && CI=1 NO_COLOR=1 WRANGLER_SEND_METRICS=false ` +
    `./node_modules/.bin/wrangler d1 migrations apply ${DATABASE} --local --persist-to ${quoteArgument(state)} ` +
    `--config wrangler.toml)`
  );
}

// ---------------------------------------------------------------------------
// Process execution
// ---------------------------------------------------------------------------

const activeChildren = new Set();

async function spawnCapture(command, argv, options) {
  const { cwd, env, timeoutMs, stdoutPath, stderrPath } = options;
  mkdirSync(dirname(stdoutPath), { recursive: true });
  const stdoutStream = createWriteStream(stdoutPath);
  const stderrStream = createWriteStream(stderrPath);
  const started = performance.now();
  let stdoutTail = "";
  let stderrTail = "";
  let stdoutBytes = 0;
  let stderrBytes = 0;
  let timedOut = false;
  let spawnError = null;

  const child = spawn(command, argv, {
    cwd,
    env,
    detached: process.platform !== "win32",
    stdio: ["ignore", "pipe", "pipe"],
  });
  activeChildren.add(child);

  child.stdout.on("data", (chunk) => {
    stdoutBytes += chunk.length;
    stdoutStream.write(chunk);
    stdoutTail = (stdoutTail + chunk.toString("utf8")).slice(-MAX_TAIL);
  });
  child.stderr.on("data", (chunk) => {
    stderrBytes += chunk.length;
    stderrStream.write(chunk);
    stderrTail = (stderrTail + chunk.toString("utf8")).slice(-MAX_TAIL);
  });
  child.on("error", (error) => {
    spawnError = error;
  });

  const timeout = setTimeout(() => {
    timedOut = true;
    killTree(child);
  }, timeoutMs);
  timeout.unref?.();

  const result = await new Promise((resolvePromise) => {
    child.on("close", (code, signal) => {
      clearTimeout(timeout);
      activeChildren.delete(child);
      resolvePromise({ code, signal });
    });
  });

  stdoutStream.end();
  stderrStream.end();
  await Promise.all([finished(stdoutStream), finished(stderrStream)]);

  return {
    exitCode: spawnError ? null : result.code,
    signal: result.signal,
    timedOut,
    spawnError: spawnError?.message ?? null,
    durationMs: Math.round(performance.now() - started),
    stdoutTail,
    stderrTail,
    stdoutBytes,
    stderrBytes,
  };
}

function killTree(child) {
  try {
    if (process.platform !== "win32" && child.pid) {
      process.kill(-child.pid, "SIGKILL");
    } else {
      child.kill("SIGKILL");
    }
  } catch {
    try {
      child.kill("SIGKILL");
    } catch {
      // The process is already gone.
    }
  }
}

// ---------------------------------------------------------------------------
// node:sqlite state builder
// ---------------------------------------------------------------------------
//
// The runner never embeds migration SQL. It reads the same files Wrangler reads
// and applies them in filename order, one transaction per file, foreign keys
// on. This is the in-memory builder the SQL and replay proofs use; the D1 state
// for bundle proofs is built by Wrangler so Miniflare sees the exact layout.

async function applyMigrationsToSqlite(db, directory = MIGRATIONS) {
  db.exec("PRAGMA foreign_keys = ON;");
  const files = readdirSync(directory)
    .filter((name) => name.endsWith(".sql"))
    .sort();
  for (const file of files) {
    const sql = readFileSync(join(directory, file), "utf8");
    db.exec("BEGIN");
    try {
      db.exec(sql);
      db.exec("COMMIT");
    } catch (error) {
      try {
        db.exec("ROLLBACK");
      } catch {
        // The transaction may already be gone; the migration error is the report.
      }
      throw new Error(`${file}: ${error.message}`, { cause: error });
    }
  }
  return files.length;
}

async function buildSqlTemplate(directory) {
  const { DatabaseSync } = await import("node:sqlite");
  const path = join(directory, "template.sqlite");
  const db = new DatabaseSync(path);
  try {
    const count = await applyMigrationsToSqlite(db);
    return { path, migrations: count };
  } finally {
    db.close();
  }
}

async function checkSqlFile(entry, templatePath, scratchDirectory) {
  const { DatabaseSync } = await import("node:sqlite");
  const selfContained = SELF_CONTAINED_SQL.has(entry.name);
  const path = selfContained ? ":memory:" : join(scratchDirectory, `${entry.stem}.sqlite`);
  if (!selfContained) copyFileSync(templatePath, path);
  const db = new DatabaseSync(path);
  try {
    db.exec("PRAGMA foreign_keys = ON;");
    if (selfContained) {
      let probes = 0;
      let bad = 0;
      for (const statement of splitStatements(readFileSync(entry.path, "utf8"))) {
        const trimmed = statement.trim();
        if (!trimmed) continue;
        if (/^(select|with|pragma)\b/i.test(trimmed)) {
          for (const row of db.prepare(trimmed).all()) {
            if (Object.hasOwn(row, "ok") && row.ok !== null && row.ok !== undefined) {
              probes += 1;
              if (Number(row.ok) !== 1) bad += 1;
            }
          }
        } else {
          db.prepare(trimmed).run();
        }
      }
      if (probes === 0) {
        return { status: "static-pass", probes: 0, detail: "self-contained file ran; no ok probes found" };
      }
      if (bad > 0) return { status: "static-fail", probes, detail: `${bad} of ${probes} ok probes failed` };
      return { status: "static-pass", probes, detail: `${probes} probes, all ok = 1` };
    }
    db.exec(readFileSync(entry.path, "utf8"));
    return { status: "static-pass", probes: null, detail: "executed against the migrated schema" };
  } catch (error) {
    return { status: "static-fail", probes: null, detail: error.message };
  } finally {
    db.close();
    if (!selfContained) {
      rmSync(path, { force: true });
      rmSync(`${path}-wal`, { force: true });
      rmSync(`${path}-shm`, { force: true });
    }
  }
}

// ---------------------------------------------------------------------------
// Bundle freshness
// ---------------------------------------------------------------------------

function sourceStats(directory, threshold) {
  let newest = 0;
  let count = 0;
  let newer = 0;
  const walk = (current) => {
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const path = join(current, entry.name);
      if (entry.isDirectory()) {
        walk(path);
      } else if (entry.isFile()) {
        const mtime = statSync(path).mtimeMs;
        if (mtime > newest) newest = mtime;
        if (mtime > threshold) newer += 1;
        count += 1;
      }
    }
  };
  if (isDirectory(directory)) walk(directory);
  return { newest, count, newer };
}

function bundleFreshness(bundle) {
  if (!bundle) return null;
  const wasm = join(bundle, "index_bg.wasm");
  if (!isFile(wasm)) return null;
  const bundleMtime = statSync(wasm).mtimeMs;
  const sources = [sourceStats(join(WORKER, "src"), bundleMtime), sourceStats(MIGRATIONS, bundleMtime)];
  if (isFile(join(WORKER, "entry.mjs"))) {
    const mtime = statSync(join(WORKER, "entry.mjs")).mtimeMs;
    sources.push({ newest: mtime, count: 1, newer: mtime > bundleMtime ? 1 : 0 });
  }
  const newestSource = Math.max(...sources.map((source) => source.newest));
  return {
    wasmMtime: new Date(bundleMtime).toISOString(),
    newestSource: newestSource ? new Date(newestSource).toISOString() : null,
    newerSourceFiles: sources.reduce((total, source) => total + source.newer, 0),
    stale: newestSource > bundleMtime,
  };
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const nodeMajor = Number.parseInt(process.versions.node.split(".")[0], 10);
  if (nodeMajor < 22) fail(`Node 22 or newer is required (found ${process.version})`);

  let entries = discover();
  entries = selectEntries(entries, options.only);

  const countsByClass = Object.fromEntries(CLASS_ORDER.map((name) => [name, 0]));
  for (const entry of entries) countsByClass[entry.class] += 1;
  const sqlCount = entries.filter((entry) => entry.kind === "sql").length;
  const mjsCount = entries.length - sqlCount;

  if (options.list) {
    printList(entries, countsByClass, mjsCount, sqlCount);
    return 0;
  }

  if (options.bundle) {
    options.bundle = resolve(options.bundle);
    for (const required of ["index.js", "index_bg.wasm"]) {
      if (!isFile(join(options.bundle, required))) {
        fail(`worker bundle is missing ${required}: ${options.bundle}`);
      }
    }
  }
  if (options.state) {
    options.state = resolve(options.state);
    if (existsSync(options.state) && !isDirectory(options.state)) {
      fail(`--state is not a directory: ${options.state}`);
    }
  }
  options.out = resolve(options.out);
  mkdirSync(options.out, { recursive: true });

  const runRoot = options.state ?? join(tmpdir(), "fullboard-proofs", `${Date.now()}-${process.pid}`);
  const logsRoot = join(options.out, "logs");
  mkdirSync(logsRoot, { recursive: true });

  const prerequisites = {
    bundle: options.bundle,
    binary: isFile(BINARY) ? BINARY : null,
    wrangler: isFile(WRANGLER) && isFile(WRANGLER_CONFIG) ? WRANGLER : null,
    cargoBuild: resolveBuildOut(),
    workerBuild: bundleFreshness(join(WORKER, "build")),
  };

  const freshness = bundleFreshness(options.bundle);
  if (prerequisites.workerBuild?.stale) {
    process.stderr.write(
      `warning: crates/fullboard/worker/build is older than ${prerequisites.workerBuild.newerSourceFiles} ` +
        `source/migration files; proofs that boot the source build are skipped until it is rebuilt\n`,
    );
  }
  if (freshness?.stale) {
    process.stderr.write(
      `warning: the bundle is older than ${freshness.newerSourceFiles} Worker source/migration files ` +
        `(bundle ${freshness.wasmMtime}, newest source ${freshness.newestSource}); bundle proofs may not reflect the tree\n`,
    );
  }
  if (prerequisites.wrangler) {
    const actual = wranglerVersion();
    const pinned = pinnedWrangler();
    if (actual && pinned && actual !== pinned) {
      process.stderr.write(`warning: Wrangler ${actual} does not match the pinned ${pinned}\n`);
    }
  }

  const results = new Map();
  const plan = [];
  for (const entry of entries) {
    const planned = planEntry(entry, options, prerequisites, runRoot);
    plan.push(planned);
    if (!entry.selected) {
      results.set(entry.name, { entry, status: "not-selected", reason: "filtered out by --only" });
      continue;
    }
    if (entry.class === "manual") {
      if (options.checkSql && entry.kind === "sql" && (entry.sqlKind === "sql-proof" || entry.sqlKind === "evidence")) {
        results.set(entry.name, {
          entry,
          status: options.dryRun ? "planned-static" : "pending-static",
          reason: "schema-only execution with --check-sql",
        });
      } else {
        results.set(entry.name, {
          entry,
          status: "manual",
          reason: manualHint(entry, { state: join(runRoot, entry.stem, "state") }),
          command: manualHint(entry, { state: join(runRoot, entry.stem, "state") }),
        });
      }
      continue;
    }
    if (planned.missing.length > 0) {
      results.set(entry.name, {
        entry,
        status: "skipped",
        reason: `missing prerequisite: ${planned.missing.join(", ")}`,
        command: formatCommand(planned.argv),
      });
      continue;
    }
    results.set(entry.name, {
      entry,
      status: options.dryRun ? "planned" : "pending",
      reason: "",
      command: formatCommand(planned.argv),
      migrationCommand: planned.migrationCommand,
    });
  }

  const totalSelected = entries.filter((entry) => entry.selected).length;
  if (options.dryRun) {
    printDryRun(results, options, countsByClass, mjsCount, sqlCount, totalSelected);
    writeReport(results, options, {
      countsByClass,
      mjsCount,
      sqlCount,
      prerequisites,
      freshness,
      runRoot,
      template: null,
      sqlTemplate: null,
    });
    return 0;
  }

  // Wrangler template state: build once, copy per proof.
  const wranglerEntries = [...results.values()].filter(
    (result) => result.status === "pending" && result.entry.state === "wrangler",
  );
  let template = null;
  let templateError = null;
  if (wranglerEntries.length > 0) {
    const directory = join(runRoot, "_template");
    rmSync(directory, { recursive: true, force: true });
    mkdirSync(directory, { recursive: true });
    const logPath = join(logsRoot, "_migrations.log");
    const command = formatCommand(
      [WRANGLER, "d1", "migrations", "apply", DATABASE, "--local", "--persist-to", directory, "--config", WRANGLER_CONFIG],
      WORKER,
    );
    process.stdout.write(`migrations: applying the Worker migration set to a template state ...\n`);
    const result = await spawnCapture(
      WRANGLER,
      ["d1", "migrations", "apply", DATABASE, "--local", "--persist-to", directory, "--config", WRANGLER_CONFIG],
      {
        cwd: WORKER,
        env: proofEnv(),
        timeoutMs: options.migrationTimeoutSec * 1000,
        stdoutPath: logPath,
        stderrPath: join(logsRoot, "_migrations.stderr.log"),
      },
    );
    if (result.exitCode !== 0) {
      templateError = result.timedOut
        ? `migration template timed out after ${options.migrationTimeoutSec}s`
        : `migration template exited ${result.exitCode ?? "spawn error"}`;
      process.stderr.write(`warning: ${templateError}; see ${relative(REPO, logPath)}\n`);
    } else {
      const checkpointed = await checkpointTemplate(directory);
      template = { path: directory, log: logPath, command, migrations: migrationCount(), checkpointed };
      process.stdout.write(`migrations: ${template.migrations} files applied\n`);
    }
  }

  // SQL template for --check-sql.
  let sqlTemplate = null;
  let sqlTemplateError = null;
  const staticEntries = [...results.values()].filter((result) => result.status === "pending-static");
  if (staticEntries.length > 0) {
    const directory = mkdtempSync(join(tmpdir(), "fullboard-proof-sql-"));
    try {
      sqlTemplate = await buildSqlTemplate(directory);
      sqlTemplate.directory = directory;
    } catch (error) {
      sqlTemplateError = error.message;
      process.stderr.write(`warning: could not build the node:sqlite schema: ${error.message}\n`);
    }
  }

  const ready = [...results.values()].filter((result) => result.status === "pending");
  const bundleFree = ready.filter((result) => result.entry.class !== "bundle");
  const bundled = ready.filter((result) => result.entry.class === "bundle");

  const execute = async (result) => {
    if (templateError && result.entry.state === "wrangler") {
      result.status = "failed";
      result.reason = templateError;
      return;
    }
    if (sqlTemplateError && result.status === "pending-static") {
      result.status = "static-fail";
      result.reason = sqlTemplateError;
      return;
    }
    if (result.status === "pending-static") {
      const started = performance.now();
      const checked = await checkSqlFile(result.entry, sqlTemplate.path, sqlTemplate.directory);
      result.status = checked.status;
      result.reason = checked.detail;
      result.probes = checked.probes;
      result.durationMs = Math.round(performance.now() - started);
      return;
    }
    await runProof(result, options, prerequisites, runRoot, logsRoot, template);
  };

  let done = 0;
  const reportProgress = (result) => {
    done += 1;
    const seconds = result.durationMs === undefined ? "" : ` (${(result.durationMs / 1000).toFixed(1)}s)`;
    process.stdout.write(
      `[${String(done).padStart(3)}/${String(ready.length + staticEntries.length).padStart(3)}] ` +
        `${result.status.padEnd(12)} ${result.entry.name}${seconds}\n`,
    );
  };

  if (options.jobs > 1 && bundleFree.length > 0) {
    await pool(bundleFree, options.jobs, async (result) => {
      await execute(result);
      reportProgress(result);
    });
  } else {
    for (const result of bundleFree) {
      await execute(result);
      reportProgress(result);
    }
  }
  for (const result of staticEntries) {
    await execute(result);
    reportProgress(result);
  }
  if (bundled.length > 0) {
    if (options.jobs > 1) process.stdout.write("bundle proofs run serially\n");
    for (const result of bundled) {
      await execute(result);
      reportProgress(result);
    }
  }

  if (sqlTemplate?.directory) rmSync(sqlTemplate.directory, { recursive: true, force: true });
  if (!options.keepState && !options.state) {
    try {
      rmSync(runRoot, { recursive: true, force: true });
    } catch (error) {
      process.stderr.write(`warning: could not remove ${runRoot}: ${error.message}\n`);
    }
  }

  const report = writeReport(results, options, {
    countsByClass,
    mjsCount,
    sqlCount,
    prerequisites,
    freshness,
    runRoot,
    template,
    sqlTemplate,
  });

  const failed = report.selected.byStatus.failed + report.selected.byStatus["static-fail"];
  return failed > 0 ? 1 : 0;
}

function planEntry(entry, options, prerequisites, runRoot) {
  const state = join(runRoot, entry.stem, "state");
  const argv = buildArgv(entry, {
    bundle: options.bundle,
    binary: prerequisites.binary ?? undefined,
    state,
  });
  const missing = [];
  if (entry.args.includes("bundle") && !options.bundle) missing.push("--bundle <worker build>");
  if (entry.args.includes("binary") && !prerequisites.binary) {
    missing.push(`migration binary (${relative(REPO, BINARY)}; build it with cargo build -p fullboard-migration --offline)`);
  }
  if (entry.state === "wrangler" && !prerequisites.wrangler) {
    missing.push("pinned Wrangler (run npm ci in crates/fullboard/worker)");
  }
  if ((entry.needs ?? []).includes("cargo-build") && !prerequisites.cargoBuild) {
    missing.push("cargo build output (cargo check -p fullboard-worker --offline)");
  }
  if ((entry.needs ?? []).includes("worker-build")) {
    if (!hasWorkerBuild()) {
      missing.push("Worker build tree (entry.mjs, build/index.js, build/worker/shim.mjs)");
    } else if (prerequisites.workerBuild?.stale) {
      missing.push(
        `fresh Worker build (crates/fullboard/worker/build is older than ${prerequisites.workerBuild.newerSourceFiles} source/migration files; rebuild it)`,
      );
    }
  }
  return {
    entry,
    argv,
    missing,
    migrationCommand: entry.state === "wrangler" ? migrationCommand(state) : null,
  };
}

async function runProof(result, options, prerequisites, runRoot, logsRoot, template) {
  const entry = result.entry;
  const logDirectory = join(logsRoot, entry.name.replace(/[^A-Za-z0-9_.-]/g, "_"));
  rmSync(logDirectory, { recursive: true, force: true });
  mkdirSync(logDirectory, { recursive: true });
  const state = join(runRoot, entry.stem, "state");

  if (entry.state === "self" || entry.state === "wrangler") {
    rmSync(state, { recursive: true, force: true });
    mkdirSync(state, { recursive: true });
  }
  if (entry.state === "wrangler") {
    if (!template) {
      result.status = "failed";
      result.reason = "migration template is unavailable";
      return;
    }
    cpSync(template.path, state, {
      recursive: true,
      ...(template.checkpointed
        ? { filter: (source) => !source.endsWith("-wal") && !source.endsWith("-shm") }
        : {}),
    });
    result.migrationsLog = relative(REPO, template.log);
    result.migrationCommand = template.command;
  }

  const argv = buildArgv(entry, {
    bundle: options.bundle,
    binary: prerequisites.binary ?? undefined,
    state,
  });
  const command = formatCommand(argv);
  writeFileSync(join(logDirectory, "command.txt"), command + "\n");
  result.command = command;
  result.argv = argv;
  result.state = entry.state === "none" ? null : relative(REPO, state);

  const timeoutSec = options.timeoutSec ?? entry.timeoutSec ?? DEFAULT_TIMEOUT_SEC;
  const stdoutPath = join(logDirectory, "stdout.log");
  const stderrPath = join(logDirectory, "stderr.log");
  const execution = await spawnCapture(process.execPath, argv, {
    cwd: REPO,
    env: proofEnv(),
    timeoutMs: timeoutSec * 1000,
    stdoutPath,
    stderrPath,
  });

  result.exitCode = execution.exitCode;
  result.signal = execution.signal;
  result.timedOut = execution.timedOut;
  result.durationMs = execution.durationMs;
  result.stdout = relative(REPO, stdoutPath);
  result.stderr = relative(REPO, stderrPath);
  result.stdoutTail = execution.stdoutTail;
  result.stderrTail = execution.stderrTail;
  result.stdoutBytes = execution.stdoutBytes;
  result.stderrBytes = execution.stderrBytes;

  if (execution.spawnError) {
    result.status = "failed";
    result.reason = `spawn failed: ${execution.spawnError}`;
  } else if (execution.timedOut) {
    result.status = "failed";
    result.reason = `timed out after ${timeoutSec}s`;
  } else if (execution.exitCode === 0) {
    result.status = "passed";
    result.reason = "";
  } else {
    result.status = "failed";
    result.reason = `exited ${execution.exitCode}${execution.signal ? ` (${execution.signal})` : ""}`;
  }
}

async function checkpointTemplate(directory) {
  const d1 = join(directory, "v3", "d1", "miniflare-D1DatabaseObject");
  if (!isDirectory(d1)) return false;
  let DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    return false;
  }
  let ok = true;
  for (const file of readdirSync(d1).filter((name) => name.endsWith(".sqlite"))) {
    try {
      const db = new DatabaseSync(join(d1, file));
      db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
      db.close();
    } catch {
      // If a checkpoint fails the copy keeps the WAL and SHM files.
      ok = false;
    }
  }
  return ok;
}

function migrationCount() {
  return readdirSync(MIGRATIONS).filter((name) => name.endsWith(".sql")).length;
}

async function pool(items, limit, worker) {
  let next = 0;
  const runners = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (true) {
      const index = next;
      next += 1;
      if (index >= items.length) return;
      await worker(items[index]);
    }
  });
  await Promise.all(runners);
}

// ---------------------------------------------------------------------------
// Reporting
// ---------------------------------------------------------------------------

function writeReport(results, options, context) {
  const proofs = [...results.values()].map((result) => {
    const entry = result.entry;
    return {
      name: entry.name,
      stem: entry.stem,
      kind: entry.kind,
      sqlKind: entry.sqlKind,
      class: entry.class,
      state: entry.state,
      selected: entry.selected,
      inferred: entry.inferred === true,
      requires: entry.requires,
      note: entry.note ?? "",
      status: result.status,
      reason: result.reason ?? "",
      command: result.command ?? (entry.class === "manual" ? manualHint(entry) : ""),
      migrationCommand: result.migrationCommand ?? null,
      statePath: result.state ?? null,
      exitCode: result.exitCode ?? null,
      signal: result.signal ?? null,
      timedOut: result.timedOut ?? false,
      durationMs: result.durationMs ?? null,
      probes: result.probes ?? null,
      stdout: result.stdout ?? null,
      stderr: result.stderr ?? null,
      stdoutTail: result.stdoutTail ?? "",
      stderrTail: result.stderrTail ?? "",
    };
  });

  const selectedProofs = proofs.filter((proof) => proof.selected);
  const selectedByStatus = Object.fromEntries(STATUS_ORDER.map((status) => [status, 0]));
  for (const proof of selectedProofs) selectedByStatus[proof.status] += 1;
  const selectedByClass = Object.fromEntries(CLASS_ORDER.map((name) => [name, 0]));
  for (const proof of selectedProofs) selectedByClass[proof.class] += 1;

  const report = {
    tool: "crates/fullboard/migration/run-proofs.mjs",
    generatedAt: new Date().toISOString(),
    repo: REPO,
    node: process.version,
    dryRun: options.dryRun,
    options: {
      bundle: options.bundle,
      state: options.state,
      out: options.out,
      only: options.only,
      jobs: options.jobs,
      checkSql: options.checkSql,
      timeoutSec: options.timeoutSec,
      migrationTimeoutSec: options.migrationTimeoutSec,
      keepState: options.keepState,
    },
    prerequisites: {
      bundle: context.prerequisites.bundle,
      binary: context.prerequisites.binary,
      wrangler: context.prerequisites.wrangler,
      cargoBuild: context.prerequisites.cargoBuild,
      workerBuild: context.prerequisites.workerBuild,
    },
    bundleFreshness: context.freshness,
    stateDirectory: options.dryRun ? null : context.runRoot,
    migrationTemplate: context.template
      ? {
          path: context.template.path,
          migrations: context.template.migrations,
          log: relative(REPO, context.template.log),
          command: context.template.command,
        }
      : null,
    inventory: {
      total: proofs.length,
      mjs: context.mjsCount,
      sql: context.sqlCount,
      byClass: context.countsByClass,
    },
    selected: {
      total: selectedProofs.length,
      byClass: selectedByClass,
      byStatus: selectedByStatus,
    },
    proofs,
  };

  mkdirSync(options.out, { recursive: true });
  const jsonPath = join(options.out, "proof-report.json");
  const markdownPath = join(options.out, "proof-report.md");
  writeFileSync(jsonPath, JSON.stringify(report, null, 2) + "\n");
  writeFileSync(markdownPath, renderMarkdown(report, options));

  printSummary(report, jsonPath, markdownPath);
  return report;
}

function printSummary(report, jsonPath, markdownPath) {
  process.stdout.write("\n");
  process.stdout.write(
    `inventory: ${report.inventory.total} fixtures (${report.inventory.mjs} .mjs, ${report.inventory.sql} .sql)\n`,
  );
  process.stdout.write(
    `classes:   ${CLASS_ORDER.map((name) => `${report.inventory.byClass[name]} ${name}`).join(", ")}\n`,
  );
  const statuses = STATUS_ORDER.filter((status) => report.selected.byStatus[status] > 0);
  process.stdout.write(
    `selected:  ${report.selected.total} - ` +
      statuses.map((status) => `${report.selected.byStatus[status]} ${status}`).join(", ") +
      "\n",
  );
  if (report.selected.byStatus.skipped > 0 && !report.options.bundle) {
    process.stdout.write("hint:      pass --bundle <fresh worker build> to run the bundle proofs\n");
  }
  process.stdout.write(`report:    ${relative(REPO, markdownPath) || markdownPath}\n`);
  process.stdout.write(`json:      ${relative(REPO, jsonPath) || jsonPath}\n`);
}

function renderMarkdown(report, options) {
  const lines = [];
  lines.push("# Proof run report");
  lines.push("");
  lines.push(`- Generated: ${report.generatedAt}`);
  lines.push(`- Node: ${report.node}`);
  lines.push(`- Mode: ${report.dryRun ? "dry run" : "execution"}`);
  lines.push(`- Bundle: \`${report.options.bundle ?? "<not provided>"}\``);
  lines.push(`- State directory: \`${report.stateDirectory ?? "<dry run>"}\``);
  lines.push(`- Migration binary: \`${report.prerequisites.binary ?? "<missing>"}\``);
  lines.push(`- Wrangler: \`${report.prerequisites.wrangler ?? "<missing>"}\``);
  lines.push(`- Cargo build output: \`${report.prerequisites.cargoBuild ?? "<missing>"}\``);
  if (report.prerequisites.workerBuild) {
    lines.push(
      `- Source Worker build: ${report.prerequisites.workerBuild.stale ? "**stale**" : "current"} ` +
        `(${report.prerequisites.workerBuild.newerSourceFiles} newer source/migration files)`,
    );
  }
  if (report.bundleFreshness) {
    lines.push(
      `- Bundle freshness: ${report.bundleFreshness.stale ? "**stale**" : "current"} ` +
        `(bundle ${report.bundleFreshness.wasmMtime}, newest source ${report.bundleFreshness.newestSource})`,
    );
  }
  lines.push("");

  lines.push("## Summary");
  lines.push("");
  lines.push("| Metric | Count |");
  lines.push("|---|---:|");
  lines.push(`| Fixtures | ${report.inventory.total} |`);
  lines.push(`| \`.mjs\` proofs | ${report.inventory.mjs} |`);
  lines.push(`| \`.sql\` proofs and inputs | ${report.inventory.sql} |`);
  lines.push(`| Selected | ${report.selected.total} |`);
  for (const status of STATUS_ORDER) {
    if (report.selected.byStatus[status] > 0) {
      lines.push(`| ${status} | ${report.selected.byStatus[status]} |`);
    }
  }
  lines.push("");

  lines.push("## Classification");
  lines.push("");
  lines.push("| Class | Inventory | Selected | Meaning |");
  lines.push("|---|---:|---:|---|");
  const meanings = {
    "bundle-free": "Runs with Node alone or with the cargo build output",
    binary: "Runs without the bundle but needs `fullboard-migration`",
    bundle: "Needs a Worker bundle; state is self-built or Wrangler-migrated",
    manual: "Needs a campaign/reference state or a human comparison",
  };
  for (const name of CLASS_ORDER) {
    lines.push(
      `| ${name} | ${report.inventory.byClass[name]} | ${report.selected.byClass[name]} | ${meanings[name]} |`,
    );
  }
  lines.push("");

  const executed = report.proofs.filter(
    (proof) => proof.selected && ["passed", "failed", "static-pass", "static-fail", "planned", "planned-static"].includes(proof.status),
  );
  lines.push("## Results");
  lines.push("");
  if (executed.length === 0) {
    lines.push("No proof was selected for execution.");
  } else {
    lines.push("| Proof | Class | State | Status | Exit | Duration | Detail |");
    lines.push("|---|---|---|---|---:|---:|---|");
    for (const proof of executed) {
      const duration = proof.durationMs === null ? "-" : `${(proof.durationMs / 1000).toFixed(1)}s`;
      const detail = proof.reason || (proof.probes !== null ? `${proof.probes} probes` : "");
      lines.push(
        `| \`${proof.name}\` | ${proof.class} | ${proof.state} | ${proof.status} | ` +
          `${proof.exitCode ?? "-"} | ${duration} | ${md(detail)} |`,
      );
    }
  }
  lines.push("");

  const notExecuted = report.proofs.filter(
    (proof) => proof.selected && ["manual", "skipped"].includes(proof.status),
  );
  if (notExecuted.length > 0) {
    lines.push("## Not executed");
    lines.push("");
    lines.push("| Proof | Class | Status | Reason / command |");
    lines.push("|---|---|---|---|");
    for (const proof of notExecuted) {
      lines.push(
        `| \`${proof.name}\` | ${proof.class} | ${proof.status} | ${md(proof.reason || proof.command)} |`,
      );
    }
    lines.push("");
  }

  const failures = report.proofs.filter(
    (proof) => proof.selected && (proof.status === "failed" || proof.status === "static-fail"),
  );
  if (failures.length > 0) {
    lines.push("## Failures");
    lines.push("");
    for (const proof of failures) {
      lines.push(`### ${proof.name}`);
      lines.push("");
      lines.push(`- Status: ${proof.status}`);
      lines.push(`- Reason: ${proof.reason || "n/a"}`);
      if (proof.exitCode !== null) lines.push(`- Exit: ${proof.exitCode}`);
      if (proof.command) lines.push(`- Command: \`${proof.command}\``);
      const tail = (proof.stderrTail || proof.stdoutTail || "").trim();
      if (tail) {
        lines.push("");
        lines.push("```text");
        lines.push(tail.slice(-4000));
        lines.push("```");
      }
      lines.push("");
    }
  }

  const notes = report.proofs.filter((proof) => proof.note);
  if (notes.length > 0) {
    lines.push("## Fixture notes");
    lines.push("");
    const seen = new Set();
    for (const proof of notes) {
      if (seen.has(proof.note)) continue;
      seen.add(proof.note);
      lines.push(`- ${proof.note}`);
    }
    lines.push("");
  }

  if (report.migrationTemplate) {
    lines.push("## Migration template");
    lines.push("");
    lines.push(`- Migrations: ${report.migrationTemplate.migrations}`);
    lines.push(`- Path: \`${report.migrationTemplate.path}\``);
    lines.push(`- Log: \`${report.migrationTemplate.log}\``);
    lines.push("");
    lines.push("```sh");
    lines.push(report.migrationTemplate.command);
    lines.push("```");
    lines.push("");
  }

  return lines.join("\n");
}

function md(value) {
  if (value === null || value === undefined || value === "") return "-";
  return String(value).replace(/\|/g, "\\|").replace(/\s+/g, " ").slice(0, 300);
}

function printList(entries, countsByClass, mjsCount, sqlCount) {
  process.stdout.write(`Proof inventory: ${entries.length} (${mjsCount} .mjs, ${sqlCount} .sql)\n`);
  process.stdout.write(`Classes: ${CLASS_ORDER.map((name) => `${countsByClass[name]} ${name}`).join(", ")}\n`);
  const inferred = entries.filter((entry) => entry.inferred);
  if (inferred.length > 0) {
    process.stderr.write(
      `warning: ${inferred.length} fixture(s) have no explicit mapping and were inferred: ` +
        inferred.map((entry) => entry.name).join(", ") +
        "\n",
    );
  }
  const width = Math.min(48, Math.max(...entries.map((entry) => entry.name.length), 5));
  process.stdout.write(
    `\n${"PROOF".padEnd(width)}  ${"KIND".padEnd(4)}  ${"CLASS".padEnd(11)}  ${"STATE".padEnd(8)}  ${"REQUIRES".padEnd(24)}  COMMAND\n`,
  );
  process.stdout.write(
    `${"-".repeat(width)}  ${"----".padEnd(4)}  ${"-----".padEnd(11)}  ${"-----".padEnd(8)}  ${"--------".padEnd(24)}  -------\n`,
  );
  for (const entry of entries) {
    const selected = entry.selected ? "" : " (not selected)";
    const command =
      entry.class === "manual" ? manualHint(entry) : formatCommand(buildArgv(entry, placeholderPaths(entry)));
    process.stdout.write(
      `${entry.name.padEnd(width)}  ${entry.kind.padEnd(4)}  ${entry.class.padEnd(11)}  ` +
        `${entry.state.padEnd(8)}  ${(entry.requires.join(",") || "-").padEnd(24)}  ${command}${selected}\n`,
    );
  }
  const notes = [...new Set(entries.filter((entry) => entry.note).map((entry) => entry.note))];
  if (notes.length > 0) {
    process.stdout.write("\nNotes:\n");
    for (const note of notes) process.stdout.write(`  - ${note}\n`);
  }
}

function placeholderPaths(entry) {
  return {
    bundle: "<bundle>",
    binary: "<migration-binary>",
    state: entry.class === "bundle" ? "<state>" : undefined,
  };
}

function printDryRun(results, options, countsByClass, mjsCount, sqlCount, totalSelected) {
  process.stdout.write(`Dry run: ${totalSelected} selected of ${mjsCount + sqlCount} fixtures\n`);
  process.stdout.write(`Classes: ${CLASS_ORDER.map((name) => `${countsByClass[name]} ${name}`).join(", ")}\n`);
  for (const result of results.values()) {
    if (!result.entry.selected) continue;
    if (result.status === "pending" || result.status === "planned") {
      process.stdout.write(`  run     ${result.entry.name}: ${result.command}\n`);
      if (result.migrationCommand) process.stdout.write(`          migrations: ${result.migrationCommand}\n`);
    } else if (result.status === "pending-static" || result.status === "planned-static") {
      process.stdout.write(`  static  ${result.entry.name}: node:sqlite schema check\n`);
    } else if (result.status === "skipped") {
      process.stdout.write(`  skip    ${result.entry.name}: ${result.reason}\n`);
    } else if (result.status === "manual") {
      process.stdout.write(`  manual  ${result.entry.name}: ${result.reason}\n`);
    }
  }
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((error) => {
    for (const child of activeChildren) killTree(child);
    process.stderr.write(`error: ${error?.stack ?? error}\n`);
    process.exitCode = 2;
  });