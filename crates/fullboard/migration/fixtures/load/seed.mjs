#!/usr/bin/env node
// Deterministic seed driver for the local load harness.
//
// The default action only writes JSONL under --out. With --binary it also
// converts each file through the existing `fullboard-migration *-sql` importer.
// With --state (and --apply) it applies the SQL to a local D1 state through
// Wrangler. With --origin (and --upload) it uploads the synthetic storage
// objects through the running Worker.
//
// It does not build the Worker, run migrations, start the Worker or modify any
// tracked configuration. See docs/load-run.md for the full sequence.

import { createHash } from "node:crypto";
import { access, mkdir, readFile, writeFile } from "node:fs/promises";
import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const STAMP = "2026-01-01T00:00:00.000+00:00";
const DATABASE = "load-db";
const COLLECTION = "items";
const BUCKET = "load-files";
const TAGS = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
const LOCAL_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);
const SCOPES = [
  "health.read",
  "documents.read",
  "documents.write",
  "collections.read",
  "files.read",
  "files.write",
  "buckets.read",
  "messages.read",
];
const TENANTS = [
  { project: "perf-load-a", key: "standard_synthetic_perf_load_a", label: "A" },
  { project: "perf-load-b", key: "standard_synthetic_perf_load_b", label: "B" },
];
const MAX_RECORDS = 200_000;
const MAX_MESSAGES = 100_000;
const MAX_FILES = 1_000;
const MAX_FILE_SIZE = 20_000_000;

class SeedError extends Error {
  constructor(message) {
    super(message);
    this.name = "SeedError";
  }
}

function usage() {
  return `Usage: node seed.mjs [options]

Generation (always runs):
  --out DIR                Output directory (default load-seed)
  --seed N                 Deterministic seed for generated values (default 20261124)
  --records N              Seed records per tenant (default 2000, max ${MAX_RECORDS})
  --messages N             Seed messages per tenant (default 200, max ${MAX_MESSAGES})
  --files N                Storage objects per tenant (default 16, max ${MAX_FILES})
  --file-size BYTES        Size of each storage object (default 1048576, max ${MAX_FILE_SIZE})

SQL generation and application:
  --binary PATH            fullboard-migration binary; writes sql/*.sql
  --state DIR              D1 persistence directory used by Wrangler
  --wrangler PATH          Wrangler executable (default crates/fullboard/worker/node_modules/.bin/wrangler)
  --apply                  Apply the generated SQL with Wrangler; requires --binary and --state

Storage upload:
  --origin URL             Running local candidate origin
  --upload                 Upload the generated files; requires --origin
  --upload-only            Upload from an existing seed-manifest.json; requires --origin
  --allow-remote-origin    Permit a non-loopback origin (off by default)

Other:
  --help                   Print this text

Exit codes: 0 success, 2 configuration or generation error.`;
}

function integer(value, name, { min = 0, max = Number.MAX_SAFE_INTEGER } = {}) {
  if (!/^\d+$/.test(String(value))) throw new SeedError(`--${name} expects a non-negative integer`);
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < min || number > max) {
    throw new SeedError(`--${name} must be between ${min} and ${max}`);
  }
  return number;
}

function parseArguments(argv) {
  const options = {
    records: 2000,
    messages: 200,
    files: 16,
    fileSize: 1_048_576,
    seed: 20261124,
    apply: false,
    upload: false,
    uploadOnly: false,
    allowRemoteOrigin: false,
  };
  const take = (index, inline, name) => {
    if (inline !== undefined) {
      if (inline === "") throw new SeedError(`--${name} requires a value`);
      return { value: inline, next: index };
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith("--")) throw new SeedError(`--${name} requires a value`);
    return { value, next: index + 1 };
  };
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (!argument.startsWith("--")) throw new SeedError(`unexpected argument "${argument}"`);
    const equals = argument.indexOf("=");
    const name = equals === -1 ? argument.slice(2) : argument.slice(2, equals);
    const inline = equals === -1 ? undefined : argument.slice(equals + 1);
    switch (name) {
      case "out": {
        const taken = take(index, inline, name);
        options.out = taken.value;
        index = taken.next;
        break;
      }
      case "seed": {
        const taken = take(index, inline, name);
        options.seed = integer(taken.value, name, { max: 4_294_967_295 });
        index = taken.next;
        break;
      }
      case "records": {
        const taken = take(index, inline, name);
        options.records = integer(taken.value, name, { min: 1, max: MAX_RECORDS });
        index = taken.next;
        break;
      }
      case "messages": {
        const taken = take(index, inline, name);
        options.messages = integer(taken.value, name, { min: 0, max: MAX_MESSAGES });
        index = taken.next;
        break;
      }
      case "files": {
        const taken = take(index, inline, name);
        options.files = integer(taken.value, name, { max: MAX_FILES });
        index = taken.next;
        break;
      }
      case "file-size": {
        const taken = take(index, inline, name);
        options.fileSize = integer(taken.value, name, { min: 1024, max: MAX_FILE_SIZE });
        index = taken.next;
        break;
      }
      case "binary": {
        const taken = take(index, inline, name);
        options.binary = taken.value;
        index = taken.next;
        break;
      }
      case "state": {
        const taken = take(index, inline, name);
        options.state = taken.value;
        index = taken.next;
        break;
      }
      case "wrangler": {
        const taken = take(index, inline, name);
        options.wrangler = taken.value;
        index = taken.next;
        break;
      }
      case "origin": {
        const taken = take(index, inline, name);
        options.origin = taken.value;
        index = taken.next;
        break;
      }
      case "apply":
        options.apply = true;
        break;
      case "upload":
        options.upload = true;
        break;
      case "upload-only":
        options.uploadOnly = true;
        break;
      case "allow-remote-origin":
        options.allowRemoteOrigin = true;
        break;
      case "help":
        options.help = true;
        break;
      default:
        throw new SeedError(`unknown option --${name}`);
    }
  }
  return options;
}

function pad(value, width) {
  return String(value).padStart(width, "0");
}

function projectScopes() {
  return [...SCOPES];
}

function projectRecord(tenant, index) {
  return {
    $id: tenant.project,
    $sequence: String(9000 + index),
    name: `Perf load tenant ${tenant.label}`,
    apis: { rest: true },
    services: { account: true, databases: true, storage: true, messaging: true, health: true, locale: true },
    keys: [{ secret: tenant.key, scopes: projectScopes() }],
  };
}

function databaseRecord(tenant, index) {
  return {
    projectId: tenant.project,
    database: {
      $id: DATABASE,
      $sequence: String(9100 + index),
      $createdAt: STAMP,
      $updatedAt: STAMP,
      name: `Load database ${tenant.label}`,
      description: "",
      enabled: true,
      type: "legacy",
      status: "ready",
    },
  };
}

function collectionRecord(tenant, index) {
  return {
    projectId: tenant.project,
    collection: {
      $id: COLLECTION,
      $sequence: String(9200 + index),
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: [],
      databaseId: DATABASE,
      name: `Load items ${tenant.label}`,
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

function storageRecord(tenant, index) {
  return {
    kind: "bucket",
    projectId: tenant.project,
    bucket: {
      $id: BUCKET,
      $sequence: String(9300 + index),
      $createdAt: STAMP,
      $updatedAt: STAMP,
      $permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
      name: `Load files ${tenant.label}`,
      description: "",
      enabled: true,
      fileSecurity: false,
      maximumFileSize: MAX_FILE_SIZE,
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

function recordDocument(tenant, ordinal, seed) {
  return {
    projectId: tenant.project,
    document: {
      $id: `seed-item-${pad(ordinal, 6)}`,
      $sequence: String(ordinal),
      $databaseId: DATABASE,
      $collectionId: COLLECTION,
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

function messageDocument(tenant, ordinal, seed) {
  return {
    projectId: tenant.project,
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

function fileId(tenant, index) {
  return `load-file-${pad(index, 3)}`;
}

function fileEntries(tenant) {
  return Array.from({ length: tenant.files }, (_, index) => ({
    id: fileId(tenant, index),
    size: tenant.fileSize,
  }));
}

function fileBytes(tenantIndex, index, size) {
  const buffer = Buffer.alloc(size);
  const fill = 0x41 + ((tenantIndex + index) % 26);
  buffer.fill(fill);
  return buffer;
}

async function writeLines(path, records) {
  let text = "";
  for (const record of records) text += JSON.stringify(record) + "\n";
  await writeFile(path, text);
}

async function writeJson(path, value) {
  await writeFile(path, JSON.stringify(value, null, 2) + "\n");
}

function detectBinary() {
  for (const candidate of ["target/debug/fullboard-migration", "target/release/fullboard-migration"]) {
    const path = resolve(process.cwd(), candidate);
    if (existsSync(path)) return path;
  }
  return null;
}

function detectWrangler() {
  const path = resolve(process.cwd(), "crates/fullboard/worker/node_modules/.bin/wrangler");
  return existsSync(path) ? path : null;
}

function runImporter(binary, mode, inputPath, outputPath) {
  const input = readFileSync(inputPath);
  const result = spawnSync(binary, [mode], {
    input,
    maxBuffer: 512 * 1024 * 1024,
    encoding: "buffer",
  });
  if (result.error) throw new SeedError(`${mode}: ${result.error.message}`);
  if (result.status !== 0) {
    const stderr = result.stderr?.toString("utf8").trim() ?? "";
    throw new SeedError(`${mode} failed with exit ${result.status}${stderr ? `: ${stderr}` : ""}`);
  }
  return writeFile(outputPath, result.stdout);
}

function applySql(wrangler, state, sqlPath) {
  const result = spawnSync(
    wrangler,
    [
      "d1",
      "execute",
      "fullboard-platform-local",
      "--local",
      "--persist-to",
      state,
      "--file",
      sqlPath,
      "--yes",
    ],
    {
      cwd: resolve(process.cwd(), "crates/fullboard/worker"),
      stdio: "inherit",
      env: { ...process.env, CI: process.env.CI ?? "1" },
    },
  );
  if (result.error) throw new SeedError(`wrangler: ${result.error.message}`);
  if (result.status !== 0) throw new SeedError(`wrangler d1 execute failed for ${sqlPath}`);
}

function validateOrigin(raw, allowRemote) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    throw new SeedError(`--origin "${raw}" is not a valid URL`);
  }
  if (!["http:", "https:"].includes(url.protocol)) throw new SeedError("--origin must use http or https");
  if (url.pathname !== "/" || url.search || url.hash) {
    throw new SeedError("--origin must be a bare scheme://host:port");
  }
  if (!LOCAL_HOSTS.has(url.hostname) && !allowRemote) {
    throw new SeedError(
      `--origin ${url.origin} is not loopback; pass --allow-remote-origin only for a reviewed staging target`,
    );
  }
  return url.origin;
}

async function uploadFile(origin, tenant, entry, bytes) {
  const form = new FormData();
  form.set("fileId", entry.id);
  form.set("file", new Blob([bytes], { type: "application/octet-stream" }), `${entry.id}.bin`);
  const response = await fetch(`${origin}/v1/storage/buckets/${BUCKET}/files`, {
    method: "POST",
    headers: {
      "x-appwrite-project": tenant.project,
      "x-appwrite-key": tenant.key,
      accept: "application/json",
      "user-agent": "fullboard-load-seed/1",
    },
    body: form,
    signal: AbortSignal.timeout(120_000),
  });
  const text = await response.text();
  if (response.status === 201 || response.status === 200) return "created";
  if (response.status === 409) {
    try {
      const body = JSON.parse(text);
      if (body?.type === "storage_file_already_exists") return "existing";
    } catch {
      // fall through to the error below
    }
  }
  let detail = text.slice(0, 500);
  try {
    const body = JSON.parse(text);
    detail = `${body.type ?? ""} ${body.message ?? ""}`.trim() || detail;
  } catch {
    // keep the raw body prefix
  }
  throw new SeedError(`upload ${entry.id} for ${tenant.project}: HTTP ${response.status} ${detail}`);
}

async function readManifest(path) {
  let text;
  try {
    text = await readFile(path, "utf8");
  } catch (error) {
    throw new SeedError(`cannot read ${path}: ${error.message}`);
  }
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new SeedError(`${path} is not valid JSON: ${error.message}`);
  }
}

async function generate(options) {
  const out = resolve(process.cwd(), options.out ?? "load-seed");
  const jsonl = resolve(out, "jsonl");
  const sql = resolve(out, "sql");
  await mkdir(jsonl, { recursive: true });
  if (options.binary) await mkdir(sql, { recursive: true });

  const tenants = TENANTS.map((tenant) => ({
    ...tenant,
    files: options.files,
    fileSize: options.fileSize,
  }));

  await writeLines(resolve(jsonl, "projects.jsonl"), tenants.map(projectRecord));
  await writeLines(resolve(jsonl, "databases.jsonl"), tenants.map(databaseRecord));
  await writeLines(resolve(jsonl, "collections.jsonl"), tenants.map(collectionRecord));
  await writeLines(resolve(jsonl, "storage.jsonl"), tenants.map(storageRecord));

  const records = [];
  const messages = [];
  for (const tenant of tenants) {
    for (let ordinal = 1; ordinal <= options.records; ordinal += 1) {
      records.push(recordDocument(tenant, ordinal, options.seed));
    }
    for (let ordinal = 1; ordinal <= options.messages; ordinal += 1) {
      messages.push(messageDocument(tenant, ordinal, options.seed));
    }
  }
  await writeLines(resolve(jsonl, "records.jsonl"), records);
  await writeLines(resolve(jsonl, "messaging.jsonl"), messages);

  const manifest = {
    version: 1,
    generatedAt: new Date().toISOString(),
    seed: options.seed,
    database: DATABASE,
    collection: COLLECTION,
    bucket: BUCKET,
    recordsPerTenant: options.records,
    messagesPerTenant: options.messages,
    filesPerTenant: options.files,
    fileSize: options.fileSize,
    tenants: tenants.map((tenant) => ({
      project: tenant.project,
      keyDigest: createHash("sha256").update(tenant.key).digest("hex").slice(0, 12),
      records: options.records,
      messages: options.messages,
      files: fileEntries(tenant).map((entry) => ({ ...entry, uploaded: false })),
    })),
  };
  const manifestPath = resolve(out, "seed-manifest.json");
  await writeJson(manifestPath, manifest);

  const report = {
    mode: "seed",
    out,
    seed: options.seed,
    generatedAt: manifest.generatedAt,
    jsonl,
    records: options.records * tenants.length,
    messages: options.messages * tenants.length,
    files: options.files * tenants.length,
    fileSize: options.fileSize,
    manifest: manifestPath,
    sql: [],
    applied: false,
    uploaded: 0,
  };
  return { out, jsonl, sql, tenants, manifest, manifestPath, report };
}

async function main() {
  const options = parseArguments(process.argv.slice(2));
  if (options.help) {
    process.stdout.write(usage() + "\n");
    return 0;
  }
  if (options.apply && !options.binary) throw new SeedError("--apply requires --binary");
  if (options.apply && !options.state) throw new SeedError("--apply requires --state");
  if ((options.upload || options.uploadOnly) && !options.origin) {
    throw new SeedError("--upload and --upload-only require --origin");
  }
  if (options.upload && options.uploadOnly) throw new SeedError("use either --upload or --upload-only");

  if (options.uploadOnly) {
    const out = resolve(process.cwd(), options.out ?? "load-seed");
    const manifestPath = resolve(out, "seed-manifest.json");
    const manifest = await readManifest(manifestPath);
    const origin = validateOrigin(options.origin, options.allowRemoteOrigin);
    let uploaded = 0;
    process.stderr.write(`uploading ${manifest.tenants.length} tenant(s) to ${origin}\n`);
    for (const [tenantIndex, tenant] of manifest.tenants.entries()) {
      const definition = TENANTS.find((item) => item.project === tenant.project);
      if (!definition) throw new SeedError(`manifest tenant ${tenant.project} has no key definition`);
      for (const [index, entry] of tenant.files.entries()) {
        const result = await uploadFile(
          origin,
          definition,
          entry,
          fileBytes(tenantIndex, index, entry.size),
        );
        if (result !== "existing") uploaded += 1;
        entry.uploaded = true;
        process.stderr.write(".");
      }
    }
    process.stderr.write(`\n${uploaded} file(s) created; rerun safely returns 409 for existing files\n`);
    await writeJson(manifestPath, manifest);
    process.stdout.write(
      JSON.stringify({ mode: "upload-only", origin, uploaded, manifest: manifestPath }, null, 2) + "\n",
    );
    return 0;
  }

  const generated = await generate(options);
  if (options.binary) {
    const binary = resolve(process.cwd(), options.binary);
    if (!existsSync(binary)) throw new SeedError(`--binary not found: ${binary}`);
    const imports = [
      ["projects-sql", "projects.jsonl", "01-projects.sql"],
      ["databases-sql", "databases.jsonl", "02-databases.sql"],
      ["collections-sql", "collections.jsonl", "03-collections.sql"],
      ["records-sql", "records.jsonl", "04-records.sql"],
      ["storage-sql", "storage.jsonl", "05-storage.sql"],
      ["messaging-sql", "messaging.jsonl", "06-messaging.sql"],
    ];
    for (const [mode, input, output] of imports) {
      const inputPath = resolve(generated.jsonl, input);
      const outputPath = resolve(generated.sql, output);
      await runImporter(binary, mode, inputPath, outputPath);
      generated.report.sql.push(outputPath);
      process.stderr.write(`${mode}: ${output}\n`);
    }
  }

  if (options.apply) {
    const state = resolve(process.cwd(), options.state);
    await access(state).catch(() => {
      throw new SeedError(`--state not found: ${state}; run the D1 migrations first`);
    });
    const wrangler = resolve(process.cwd(), options.wrangler ?? "crates/fullboard/worker/node_modules/.bin/wrangler");
    if (!existsSync(wrangler)) throw new SeedError(`wrangler not found: ${wrangler}`);
    for (const sql of generated.report.sql) {
      process.stderr.write(`apply ${sql}\n`);
      applySql(wrangler, state, sql);
    }
    generated.report.applied = true;
  }

  if (options.upload) {
    const origin = validateOrigin(options.origin, options.allowRemoteOrigin);
    process.stderr.write(`uploading ${generated.manifest.tenants.length} tenant(s) to ${origin}\n`);
    for (const [tenantIndex, tenant] of generated.manifest.tenants.entries()) {
      const definition = TENANTS.find((item) => item.project === tenant.project);
      for (const [index, entry] of tenant.files.entries()) {
        const result = await uploadFile(
          origin,
          definition,
          entry,
          fileBytes(tenantIndex, index, entry.size),
        );
        if (result !== "existing") generated.report.uploaded += 1;
        entry.uploaded = true;
        process.stderr.write(".");
      }
    }
    process.stderr.write(`\n${generated.report.uploaded} file(s) created\n`);
    await writeJson(generated.manifestPath, generated.manifest);
  }

  process.stdout.write(JSON.stringify(generated.report, null, 2) + "\n");
  return 0;
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((error) => {
    process.stderr.write(`seed error: ${error?.message ?? error}\n`);
    process.exitCode = 2;
  });