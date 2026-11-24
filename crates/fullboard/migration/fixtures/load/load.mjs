#!/usr/bin/env node
// Local HTTP load harness for the Rust Worker candidate.
//
// The harness is a measurement tool, not a proof of production behaviour. It
// sends a weighted mix of health, records list/create, storage download and
// messaging list requests against an already-running local origin, and writes
// requests.jsonl, summary.json and report.md. It never boots the Worker, seeds
// state or changes configuration.
//
// Usage (see docs/load-run.md for the full workflow):
//
//   node crates/fullboard/migration/fixtures/load/load.mjs \
//     --origin http://127.0.0.1:8787 --profile nominal
//
//   node crates/fullboard/migration/fixtures/load/load.mjs \
//     --origin http://127.0.0.1:8787 --project perf-load-a \
//     --key standard_synthetic_perf_load_a --profile nominal --dry-run
//
// Exit codes: 0 pass, 1 diagnostic envelope miss, 2 configuration/run error,
// 3 harness-limited (the completed-RPS floor was missed while the Node event
// loop was saturated).

import { createHash, randomUUID } from "node:crypto";
import { createWriteStream } from "node:fs";
import { access, mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { monitorEventLoopDelay } from "node:perf_hooks";

const HERE = dirname(fileURLToPath(import.meta.url));
const CATALOG_PATH = resolve(HERE, "profiles.json");
const REQUIRED_ROUTES = ["health", "records-list", "records-create", "storage-download", "messaging-list"];
const LATENCY_CLASSES = ["R", "W", "D1"];
const TAGS = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
const LOCAL_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);
const MAX_CONCURRENCY = 512;

class ConfigError extends Error {
  constructor(details) {
    super(Array.isArray(details) ? details.join("\n") : details);
    this.name = "ConfigError";
    this.details = Array.isArray(details) ? details : [details];
  }
}

function usage() {
  return `Usage: node load.mjs [options]

Candidate:
  --origin URL             Local candidate origin (default http://127.0.0.1:8787)

Tenant selection (default: the two tenants in profiles.json):
  --project ID             Single project ID; requires --key
  --key SECRET             Project key for --project
  --tenant ID:SECRET       Repeatable project/key pair; replaces the defaults
  --manifest PATH          Seed manifest from seed.mjs (file ids per project)

Profile and bounds:
  --profile NAME           nominal | peak | noisy (default nominal)
  --duration SECONDS       Measured window; 0 is allowed with --iterations
  --iterations N           Stop after N measured requests (whichever bound hits first)
  --warmup SECONDS         Unmeasured warmup before the measured window
  --concurrency N          Fixed number of in-flight clients
  --think-ms N             Pause after each request, per client (default 0)
  --timeout-ms N           Per-request timeout (default 30000)
  --seed N                 Deterministic workload seed (default 20261124)

Resources:
  --database ID            Database ID (default load-db)
  --collection ID          Collection ID (default items)
  --bucket ID              Bucket ID (default load-files)
  --file-id ID             Repeatable storage file ID for every tenant; otherwise discovered by API

Output and safety:
  --out DIR                Result directory (default load-results/<timestamp>-<profile>)
  --force                  Overwrite an existing requests.jsonl in --out
  --allow-remote-origin    Permit a non-loopback origin (off by default)
  --dry-run                Validate configuration and print JSON; sends no traffic
  --help                   Print this text

The measured mix and latency envelopes come from profiles.json. The harness
never records keys, cookies or request bodies.`;
}

function parseTenant(text) {
  const separator = text.indexOf(":");
  if (separator <= 0 || separator === text.length - 1) {
    throw new ConfigError(`--tenant expects ID:SECRET, got "${text}"`);
  }
  return { project: text.slice(0, separator), key: text.slice(separator + 1) };
}

function integer(value, name, { min = Number.MIN_SAFE_INTEGER, max = Number.MAX_SAFE_INTEGER } = {}) {
  if (!/^-?\d+$/.test(String(value))) {
    throw new ConfigError(`--${name} expects an integer, got "${value}"`);
  }
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < min || number > max) {
    throw new ConfigError(`--${name} must be between ${min} and ${max}, got ${value}`);
  }
  return number;
}

function parseArguments(argv) {
  const options = { tenants: [], fileIds: [], dryRun: false, force: false, allowRemoteOrigin: false };
  const take = (index, inline, name) => {
    if (inline !== undefined) {
      if (inline === "") throw new ConfigError(`--${name} requires a value`);
      return { value: inline, next: index };
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith("--")) {
      throw new ConfigError(`--${name} requires a value`);
    }
    return { value, next: index + 1 };
  };
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (!argument.startsWith("--")) {
      throw new ConfigError(`unexpected argument "${argument}"`);
    }
    const equals = argument.indexOf("=");
    const name = equals === -1 ? argument.slice(2) : argument.slice(2, equals);
    const inline = equals === -1 ? undefined : argument.slice(equals + 1);
    switch (name) {
      case "origin": {
        const taken = take(index, inline, name);
        options.origin = taken.value;
        index = taken.next;
        break;
      }
      case "project": {
        const taken = take(index, inline, name);
        options.project = taken.value;
        index = taken.next;
        break;
      }
      case "key": {
        const taken = take(index, inline, name);
        options.key = taken.value;
        index = taken.next;
        break;
      }
      case "tenant": {
        const taken = take(index, inline, name);
        options.tenants.push(parseTenant(taken.value));
        index = taken.next;
        break;
      }
      case "manifest": {
        const taken = take(index, inline, name);
        options.manifest = taken.value;
        index = taken.next;
        break;
      }
      case "profile": {
        const taken = take(index, inline, name);
        options.profile = taken.value;
        index = taken.next;
        break;
      }
      case "duration": {
        const taken = take(index, inline, name);
        options.duration = integer(taken.value, name, { min: 0, max: 86_400 });
        index = taken.next;
        break;
      }
      case "iterations": {
        const taken = take(index, inline, name);
        options.iterations = integer(taken.value, name, { min: 1, max: 10_000_000 });
        index = taken.next;
        break;
      }
      case "warmup": {
        const taken = take(index, inline, name);
        options.warmup = integer(taken.value, name, { min: 0, max: 3_600 });
        index = taken.next;
        break;
      }
      case "concurrency": {
        const taken = take(index, inline, name);
        options.concurrency = integer(taken.value, name, { min: 1, max: MAX_CONCURRENCY });
        index = taken.next;
        break;
      }
      case "think-ms": {
        const taken = take(index, inline, name);
        options.thinkMs = integer(taken.value, name, { min: 0, max: 60_000 });
        index = taken.next;
        break;
      }
      case "timeout-ms": {
        const taken = take(index, inline, name);
        options.timeoutMs = integer(taken.value, name, { min: 100, max: 300_000 });
        index = taken.next;
        break;
      }
      case "seed": {
        const taken = take(index, inline, name);
        options.seed = integer(taken.value, name, { min: 0, max: 4_294_967_295 });
        index = taken.next;
        break;
      }
      case "database": {
        const taken = take(index, inline, name);
        options.database = taken.value;
        index = taken.next;
        break;
      }
      case "collection": {
        const taken = take(index, inline, name);
        options.collection = taken.value;
        index = taken.next;
        break;
      }
      case "bucket": {
        const taken = take(index, inline, name);
        options.bucket = taken.value;
        index = taken.next;
        break;
      }
      case "file-id": {
        const taken = take(index, inline, name);
        options.fileIds.push(taken.value);
        index = taken.next;
        break;
      }
      case "out": {
        const taken = take(index, inline, name);
        options.out = taken.value;
        index = taken.next;
        break;
      }
      case "dry-run":
        options.dryRun = true;
        break;
      case "force":
        options.force = true;
        break;
      case "allow-remote-origin":
        options.allowRemoteOrigin = true;
        break;
      case "help":
        options.help = true;
        break;
      default:
        throw new ConfigError(`unknown option --${name}`);
    }
  }
  return options;
}

async function readJson(path, label) {
  let text;
  try {
    text = await readFile(path, "utf8");
  } catch (error) {
    throw new ConfigError(`${label} not found at ${path}: ${error.message}`);
  }
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new ConfigError(`${label} at ${path} is not valid JSON: ${error.message}`);
  }
}

function validId(value) {
  return typeof value === "string" && /^[A-Za-z0-9][A-Za-z0-9._-]{0,35}$/.test(value);
}

function normalizeWeights(entries) {
  const positive = entries.filter((entry) => entry.weight > 0);
  const total = positive.reduce((sum, entry) => sum + entry.weight, 0);
  if (total <= 0) throw new ConfigError("workload weights must have a positive total");
  let cumulative = 0;
  return positive.map((entry) => {
    cumulative += entry.weight / total;
    return { ...entry, threshold: cumulative };
  });
}

function pickWeighted(picker, value) {
  for (const entry of picker) {
    if (value < entry.threshold) return entry;
  }
  return picker[picker.length - 1];
}

function mulberry32(seed) {
  let state = seed >>> 0;
  return function random() {
    state = (state + 0x6d2b79f5) | 0;
    let value = Math.imul(state ^ (state >>> 15), 1 | state);
    value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
    return ((value ^ (value >>> 14)) >>> 0) / 4_294_967_296;
  };
}

function round(value, digits = 2) {
  if (value === null || value === undefined || !Number.isFinite(value)) return null;
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}

function percentile(sorted, fraction) {
  if (sorted.length === 0) return null;
  const rank = Math.ceil(fraction * sorted.length) - 1;
  return sorted[Math.min(sorted.length - 1, Math.max(0, rank))];
}

function summarizeLatency(values) {
  if (values.length === 0) {
    return { count: 0, p50: null, p95: null, p99: null, max: null, mean: null };
  }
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

function statusKey(result) {
  return result.status > 0 ? String(result.status) : "network";
}

function bump(record, key) {
  record[key] = (record[key] ?? 0) + 1;
}

function validateCatalog(catalog, errors) {
  if (!catalog || typeof catalog !== "object") {
    errors.push("profiles.json must contain a JSON object");
    return null;
  }
  if (catalog.version !== 1) errors.push("profiles.json: unsupported version (expected 1)");
  if (!Array.isArray(catalog.defaultTenants) || catalog.defaultTenants.length === 0) {
    errors.push("profiles.json: defaultTenants must be a non-empty array");
  } else {
    for (const [index, tenant] of catalog.defaultTenants.entries()) {
      if (!validId(tenant?.project)) errors.push(`profiles.json: defaultTenants[${index}].project is invalid`);
      if (typeof tenant?.key !== "string" || tenant.key.length < 8) {
        errors.push(`profiles.json: defaultTenants[${index}].key is missing`);
      }
    }
  }
  for (const field of ["database", "collection", "bucket"]) {
    if (!validId(catalog.resources?.[field])) errors.push(`profiles.json: resources.${field} is invalid`);
  }
  if (!catalog.profiles || typeof catalog.profiles !== "object") {
    errors.push("profiles.json: profiles must be an object");
    return catalog;
  }
  if (!catalog.profiles[catalog.defaultProfile]) {
    errors.push(`profiles.json: defaultProfile "${catalog.defaultProfile}" is missing`);
  }
  for (const [name, profile] of Object.entries(catalog.profiles)) {
    const prefix = `profiles.${name}`;
    if (typeof profile.description !== "string") errors.push(`${prefix}.description must be a string`);
    for (const field of ["durationSeconds", "warmupSeconds", "concurrency", "targetRps", "completedRpsFloor"]) {
      if (!Number.isInteger(profile[field]) || profile[field] < 0) {
        errors.push(`${prefix}.${field} must be a non-negative integer`);
      }
    }
    if (profile.concurrency < 1 || profile.concurrency > MAX_CONCURRENCY) {
      errors.push(`${prefix}.concurrency must be between 1 and ${MAX_CONCURRENCY}`);
    }
    if (!(profile.errorRateMax >= 0 && profile.errorRateMax <= 1)) {
      errors.push(`${prefix}.errorRateMax must be between 0 and 1`);
    }
    if (!Number.isInteger(profile.maxServerErrors) || profile.maxServerErrors < 0) {
      errors.push(`${prefix}.maxServerErrors must be a non-negative integer`);
    }
    if (!Array.isArray(profile.tenantShares) || profile.tenantShares.length === 0) {
      errors.push(`${prefix}.tenantShares must be a non-empty array`);
    } else if (!profile.tenantShares.every((share) => Number.isFinite(share) && share > 0)) {
      errors.push(`${prefix}.tenantShares must contain positive numbers`);
    }
    if (!profile.mix || typeof profile.mix !== "object") {
      errors.push(`${prefix}.mix must be an object`);
    } else {
      for (const route of REQUIRED_ROUTES) {
        if (!Number.isFinite(profile.mix[route]) || profile.mix[route] < 0) {
          errors.push(`${prefix}.mix.${route} must be a non-negative number`);
        }
      }
      const total = REQUIRED_ROUTES.reduce((sum, route) => sum + (Number(profile.mix[route]) || 0), 0);
      if (total <= 0) errors.push(`${prefix}.mix must have a positive total`);
    }
    if (!profile.latencyMs || typeof profile.latencyMs !== "object") {
      errors.push(`${prefix}.latencyMs must be an object`);
    } else {
      for (const className of LATENCY_CLASSES) {
        const envelope = profile.latencyMs[className];
        if (!envelope || !(envelope.p95 > 0) || !(envelope.p99 > 0)) {
          errors.push(`${prefix}.latencyMs.${className} must define positive p95 and p99`);
        }
      }
    }
  }
  return catalog;
}

function resolveOrigin(raw, allowRemote, errors) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    errors.push(`--origin "${raw}" is not a valid URL`);
    return null;
  }
  if (!["http:", "https:"].includes(url.protocol)) {
    errors.push("--origin must use http or https");
  }
  if (url.pathname !== "/" || url.search || url.hash) {
    errors.push("--origin must be a bare scheme://host:port, without a path, query or fragment");
  }
  if (!LOCAL_HOSTS.has(url.hostname) && !allowRemote) {
    errors.push(
      `--origin ${url.origin} is not a loopback address; pass --allow-remote-origin only for a reviewed staging target`,
    );
  }
  return url.origin;
}

function resolveTenants(options, catalog, errors) {
  let tenants;
  if (options.project || options.key) {
    if (!options.project || !options.key) {
      errors.push("--project and --key must be provided together");
      return [];
    }
    if (options.tenants.length > 0) {
      errors.push("use either --project/--key or --tenant, not both");
      return [];
    }
    tenants = [{ project: options.project, key: options.key }];
  } else if (options.tenants.length > 0) {
    tenants = options.tenants;
  } else {
    tenants = catalog.defaultTenants ?? [];
  }
  const seen = new Set();
  for (const [index, tenant] of tenants.entries()) {
    if (!validId(tenant.project)) errors.push(`tenant ${index + 1}: invalid project ID "${tenant.project}"`);
    if (typeof tenant.key !== "string" || tenant.key.length < 8) {
      errors.push(`tenant ${index + 1}: key is missing or too short`);
    }
    if (seen.has(tenant.project)) errors.push(`tenant ${index + 1}: duplicate project ID "${tenant.project}"`);
    seen.add(tenant.project);
  }
  if (tenants.length > 16) errors.push("at most 16 tenants are supported");
  return tenants.map((tenant) => ({ ...tenant }));
}

function resolveShares(profile, tenants, errors, warnings) {
  const shares = profile.tenantShares;
  if (shares.length !== tenants.length) {
    warnings.push(
      `profile tenantShares has ${shares.length} entries but ${tenants.length} tenant(s) were selected; ` +
        "using equal shares",
    );
    return tenants.map(() => 1 / tenants.length);
  }
  const total = shares.reduce((sum, value) => sum + value, 0);
  return shares.map((value) => value / total);
}

async function buildConfig(options, catalog) {
  const errors = [];
  const warnings = [];
  validateCatalog(catalog, errors);

  if (options.help) return { help: true, errors };
  if (options.seed === undefined) options.seed = 20261124;
  if (options.thinkMs === undefined) options.thinkMs = 0;
  if (options.timeoutMs === undefined) options.timeoutMs = 30000;

  const profileName = options.profile ?? catalog.defaultProfile;
  const profile = catalog.profiles?.[profileName];
  if (!profile) {
    errors.push(`unknown profile "${profileName}"; expected one of ${Object.keys(catalog.profiles ?? {}).join(", ")}`);
  }

  const origin = resolveOrigin(options.origin ?? "http://127.0.0.1:8787", options.allowRemoteOrigin, errors);
  const tenants = resolveTenants(options, catalog, errors);

  const database = options.database ?? catalog.resources?.database;
  const collection = options.collection ?? catalog.resources?.collection;
  const bucket = options.bucket ?? catalog.resources?.bucket;
  for (const [name, value] of [
    ["database", database],
    ["collection", collection],
    ["bucket", bucket],
  ]) {
    if (!validId(value)) errors.push(`--${name} "${value}" is not a valid resource ID`);
  }

  let manifest = null;
  if (options.manifest) {
    try {
      manifest = await readJson(resolve(process.cwd(), options.manifest), "--manifest");
    } catch (error) {
      errors.push(error.message);
    }
    if (manifest && !Array.isArray(manifest.tenants)) {
      errors.push("--manifest: tenants must be an array");
    }
  }
  const manifestFiles = new Map();
  if (Array.isArray(manifest?.tenants)) {
    for (const tenant of manifest.tenants) {
      if (!Array.isArray(tenant.files)) {
        errors.push(`--manifest: tenant ${tenant.project} has no files array`);
        continue;
      }
      manifestFiles.set(
        tenant.project,
        tenant.files
          .map((file) => (typeof file === "string" ? file : file?.id))
          .filter((id) => typeof id === "string"),
      );
    }
  }

  const selectedTenants = tenants.map((tenant) => {
    const fromManifest = manifestFiles.get(tenant.project) ?? [];
    const files = options.fileIds.length > 0 ? options.fileIds : fromManifest;
    return { ...tenant, files };
  });

  const durationSeconds = options.duration ?? profile?.durationSeconds ?? 0;
  const iterations = options.iterations ?? null;
  const warmupSeconds = options.warmup ?? profile?.warmupSeconds ?? 0;
  const concurrency = options.concurrency ?? profile?.concurrency ?? 1;
  if (profile && durationSeconds <= 0 && iterations === null) {
    errors.push("a run needs --duration > 0 or --iterations");
  }
  if (warmupSeconds < 0) errors.push("--warmup must be non-negative");
  if (concurrency < 1 || concurrency > MAX_CONCURRENCY) {
    errors.push(`--concurrency must be between 1 and ${MAX_CONCURRENCY}`);
  }
  if (concurrency > 256) {
    errors.push("--concurrency above 256 is refused; split the run across processes instead");
  }

  const shares = profile ? resolveShares(profile, selectedTenants, errors, warnings) : [];
  const mix = profile
    ? REQUIRED_ROUTES.map((name) => ({ name, weight: Number(profile.mix?.[name]) || 0 }))
    : [];
  const mixTotal = mix.reduce((sum, entry) => sum + entry.weight, 0);
  if (mixTotal <= 0 && profile) errors.push("profile mix must have a positive total");
  for (const entry of mix) {
    if (entry.weight <= 0) errors.push(`profile mix must include a positive weight for ${entry.name}`);
  }
  const routePicker = mixTotal > 0 ? normalizeWeights(mix) : [];

  const outDirectory =
    options.out ??
    resolve("load-results", `${new Date().toISOString().replace(/[:.]/g, "-")}-${profileName}`);

  const config = {
    mode: options.dryRun ? "dry-run" : "run",
    origin,
    profile: profileName,
    profileDescription: profile?.description ?? "",
    tenants: selectedTenants,
    database,
    collection,
    bucket,
    manifest: options.manifest ? resolve(process.cwd(), options.manifest) : null,
    durationSeconds,
    iterations,
    warmupSeconds,
    concurrency,
    thinkMs: options.thinkMs,
    timeoutMs: options.timeoutMs,
    seed: options.seed,
    outDirectory: resolve(process.cwd(), outDirectory),
    force: options.force,
    allowRemoteOrigin: options.allowRemoteOrigin,
    tenantShares: shares,
    warnings,
    routes: routePicker.map((route) => route.name),
    routePicker,
    thresholds: profile
      ? {
          latencyMs: profile.latencyMs,
          completedRpsFloor: profile.completedRpsFloor,
          targetRps: profile.targetRps,
          maxServerErrors: profile.maxServerErrors,
          errorRateMax: profile.errorRateMax,
        }
      : null,
    seedScript: resolve(HERE, "seed.mjs"),
    dryRun: options.dryRun === true,
  };

  if (errors.length > 0) throw new ConfigError(errors);
  return config;
}

function describeRoute(name, config) {
  const base = {
    health: { method: "GET", path: "/v1/health" },
    "records-list": {
      method: "GET",
      path: `/v1/databases/${config.database}/collections/${config.collection}/documents?queries[]=...`,
    },
    "records-create": {
      method: "POST",
      path: `/v1/databases/${config.database}/collections/${config.collection}/documents`,
    },
    "storage-download": {
      method: "GET",
      path: `/v1/storage/buckets/${config.bucket}/files/{fileId}/download`,
    },
    "messaging-list": { method: "GET", path: "/v1/messaging/messages?queries[]=..." },
  }[name];
  return { name, ...base };
}

function routePath(name, context) {
  const { config, tenant, rng, index } = context;
  switch (name) {
    case "health":
      return "/v1/health";
    case "records-list": {
      const params = new URLSearchParams();
      params.append("queries[]", JSON.stringify({ method: "limit", values: [25] }));
      if (rng() < 0.3) {
        params.append("queries[]", JSON.stringify({ method: "orderAsc", attribute: "ordinal" }));
        params.append("queries[]", JSON.stringify({ method: "offset", values: [Math.floor(rng() * 32) * 25] }));
      }
      return `/v1/databases/${config.database}/collections/${config.collection}/documents?${params.toString()}`;
    }
    case "records-create":
      return `/v1/databases/${config.database}/collections/${config.collection}/documents`;
    case "storage-download": {
      const files = tenant.files.length > 0 ? tenant.files : config.fileIds;
      const id = files[index % files.length];
      return `/v1/storage/buckets/${config.bucket}/files/${id}/download`;
    }
    case "messaging-list": {
      const params = new URLSearchParams();
      params.append("queries[]", JSON.stringify({ method: "limit", values: [20] }));
      return `/v1/messaging/messages?${params.toString()}`;
    }
    default:
      throw new Error(`unsupported route ${name}`);
  }
}

function routeBody(name, context) {
  if (name !== "records-create") return undefined;
  const phaseCode = context.phase === "warmup" ? "w" : "m";
  const documentId = `load-${context.runToken}-${phaseCode}-${context.index}`;
  context.recordId = documentId;
  return JSON.stringify({
    documentId,
    data: {
      title: `Load record ${context.index}`,
      ordinal: context.index % 1_000_000,
      tag: TAGS[Math.floor(context.rng() * TAGS.length)],
      note: "synthetic load record",
    },
  });
}

function requestHeaders(context) {
  const { config, tenant, runToken, phase, index } = context;
  const headers = {
    "x-appwrite-project": tenant.project,
    "x-appwrite-key": tenant.key,
    "x-perf-id": context.perfId ?? `${runToken}-${phase}-${index}`,
    accept: "application/json",
    "user-agent": "fullboard-load/1",
  };
  if (context.method === "POST") headers["content-type"] = "application/json";
  return headers;
}

async function readResponse(response) {
  if (response.status >= 400) {
    const text = await response.text();
    let errorType = null;
    if (text.length <= 65_536) {
      try {
        const body = JSON.parse(text);
        if (typeof body?.type === "string") errorType = body.type;
      } catch {
        // Error bodies are not always JSON; the status is still recorded.
      }
    }
    return { bytes: Buffer.byteLength(text), errorType };
  }
  if (!response.body) {
    const buffer = await response.arrayBuffer();
    return { bytes: buffer.byteLength, errorType: null };
  }
  const reader = response.body.getReader();
  let bytes = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
  }
  return { bytes, errorType: null };
}

async function execute(context) {
  const { config, tenant, route, method, path, body } = context;
  const startedAt = Date.now();
  const started = performance.now();
  let status = 0;
  let bytes = 0;
  let errorType = null;
  let networkError = null;
  try {
    const response = await fetch(config.origin + path, {
      method,
      headers: requestHeaders({ ...context, method }),
      body,
      signal: AbortSignal.timeout(config.timeoutMs),
    });
    status = response.status;
    const read = await readResponse(response);
    bytes = read.bytes;
    errorType = read.errorType;
  } catch (error) {
    networkError = error?.name === "TimeoutError" || error?.name === "AbortError" ? "timeout" : "network";
    errorType = error?.name ?? "Error";
  }
  const ms = performance.now() - started;
  return {
    seq: context.index,
    perfId: context.perfId,
    recordId: context.recordId ?? null,
    tenant: tenant.project,
    route: route.name,
    class: route.class,
    method,
    path,
    status,
    ms: round(ms),
    bytes,
    error: networkError,
    errorType,
  };
}

function createStats(tenants) {
  const tenantsMap = new Map();
  for (const tenant of tenants) {
    tenantsMap.set(tenant.project, {
      project: tenant.project,
      attempted: 0,
      completed: 0,
      success: 0,
      client: 0,
      server: 0,
      rate: 0,
      network: 0,
      timeout: 0,
      statuses: {},
      bytes: 0,
      downloads: 0,
      writes: 0,
      latenciesByClass: { R: [], W: [], D1: [] },
    });
  }
  return {
    attempted: 0,
    completed: 0,
    success: 0,
    client: 0,
    server: 0,
    rate: 0,
    network: 0,
    timeout: 0,
    statuses: {},
    bytes: 0,
    downloads: 0,
    writes: 0,
    routes: new Map(),
    tenants: tenantsMap,
  };
}

function recordResult(stats, result) {
  stats.attempted += 1;
  bump(stats.statuses, statusKey(result));
  if (result.status > 0) stats.completed += 1;
  let outcome;
  if (result.error === "timeout") {
    stats.network += 1;
    stats.timeout += 1;
    outcome = "network";
  } else if (result.error) {
    stats.network += 1;
    outcome = "network";
  } else if (result.status >= 500) {
    stats.server += 1;
    outcome = "server";
  } else if (result.status === 429) {
    stats.rate += 1;
    outcome = "rate";
  } else if (result.status >= 400) {
    stats.client += 1;
    outcome = "client";
  } else if (result.status >= 200 && result.status < 300) {
    stats.success += 1;
    outcome = "success";
  } else {
    stats.client += 1;
    outcome = "client";
  }

  let routeStats = stats.routes.get(result.route);
  if (!routeStats) {
    routeStats = {
      name: result.route,
      class: result.class,
      attempted: 0,
      completed: 0,
      success: 0,
      client: 0,
      server: 0,
      rate: 0,
      network: 0,
      timeout: 0,
      statuses: {},
      latencies: [],
      bytes: 0,
      downloads: 0,
      writes: 0,
    };
    stats.routes.set(result.route, routeStats);
  }
  routeStats.attempted += 1;
  bump(routeStats.statuses, statusKey(result));
  if (result.status > 0) routeStats.completed += 1;

  const tenantStats = stats.tenants.get(result.tenant);
  if (tenantStats) {
    tenantStats.attempted += 1;
    bump(tenantStats.statuses, statusKey(result));
    if (result.status > 0) tenantStats.completed += 1;
    if (outcome === "success") {
      tenantStats.success += 1;
      if (routeStats.class in tenantStats.latenciesByClass) {
        tenantStats.latenciesByClass[routeStats.class].push(result.ms);
      }
    } else if (outcome === "client") tenantStats.client += 1;
    else if (outcome === "server") tenantStats.server += 1;
    else if (outcome === "rate") tenantStats.rate += 1;
    else if (outcome === "network") {
      tenantStats.network += 1;
      if (result.error === "timeout") tenantStats.timeout += 1;
    }
    if (outcome === "success") {
      tenantStats.bytes += result.bytes;
      if (result.route === "storage-download") tenantStats.downloads += 1;
      if (result.method === "POST") tenantStats.writes += 1;
    }
  }

  if (outcome === "success") {
    routeStats.success += 1;
    routeStats.latencies.push(result.ms);
    routeStats.bytes += result.bytes;
    if (result.route === "storage-download") routeStats.downloads += 1;
    if (result.method === "POST") routeStats.writes += 1;
    stats.bytes += result.bytes;
    if (result.route === "storage-download") stats.downloads += 1;
    if (result.method === "POST") stats.writes += 1;
  } else if (outcome === "client") routeStats.client += 1;
  else if (outcome === "server") routeStats.server += 1;
  else if (outcome === "rate") routeStats.rate += 1;
  else if (outcome === "network") {
    routeStats.network += 1;
    if (result.error === "timeout") routeStats.timeout += 1;
  }
}

function finalizeStats(stats, seconds) {
  const attempted = stats.attempted;
  const completed = stats.completed;
  const errorRate = attempted > 0 ? (stats.server + stats.rate + stats.network) / attempted : 0;
  const classLatencies = { R: [], W: [], D1: [] };
  let allLatencies = [];
  for (const route of stats.routes.values()) {
    allLatencies = allLatencies.concat(route.latencies);
    if (classLatencies[route.class]) classLatencies[route.class] = classLatencies[route.class].concat(route.latencies);
  }
  const routes = {};
  for (const [name, route] of stats.routes.entries()) {
    routes[name] = {
      class: route.class,
      attempted: route.attempted,
      completed: route.completed,
      success: route.success,
      clientErrors: route.client,
      rateLimited: route.rate,
      serverErrors: route.server,
      networkErrors: route.network,
      timeouts: route.timeout,
      statuses: sortObject(route.statuses),
      latencyMs: summarizeLatency(route.latencies),
      bytes: route.bytes,
      downloads: route.downloads,
      writes: route.writes,
    };
  }
  const tenants = {};
  for (const [project, tenant] of stats.tenants.entries()) {
    const all = tenant.latenciesByClass.R.concat(tenant.latenciesByClass.W, tenant.latenciesByClass.D1);
    tenants[project] = {
      attempted: tenant.attempted,
      completed: tenant.completed,
      success: tenant.success,
      clientErrors: tenant.client,
      rateLimited: tenant.rate,
      serverErrors: tenant.server,
      networkErrors: tenant.network,
      timeouts: tenant.timeout,
      statuses: sortObject(tenant.statuses),
      latencyMs: summarizeLatency(all),
      latencyByClass: {
        R: summarizeLatency(tenant.latenciesByClass.R),
        W: summarizeLatency(tenant.latenciesByClass.W),
        D1: summarizeLatency(tenant.latenciesByClass.D1),
      },
      bytes: tenant.bytes,
      downloads: tenant.downloads,
      writes: tenant.writes,
    };
  }
  return {
    seconds: round(seconds, 3),
    attempted,
    completed,
    success: stats.success,
    clientErrors: stats.client,
    rateLimited: stats.rate,
    serverErrors: stats.server,
    networkErrors: stats.network,
    timeouts: stats.timeout,
    errorRate: round(errorRate, 6),
    completedRps: round(seconds > 0 ? completed / seconds : 0, 2),
    writeRps: round(seconds > 0 ? stats.writes / seconds : 0, 2),
    downloadBytesPerSecond: round(seconds > 0 ? stats.bytes / seconds : 0, 2),
    bytes: stats.bytes,
    downloads: stats.downloads,
    writes: stats.writes,
    statuses: sortObject(stats.statuses),
    latencyMs: {
      all: summarizeLatency(allLatencies),
      byClass: {
        R: summarizeLatency(classLatencies.R),
        W: summarizeLatency(classLatencies.W),
        D1: summarizeLatency(classLatencies.D1),
      },
      byRoute: Object.fromEntries(Object.entries(routes).map(([name, route]) => [name, route.latencyMs])),
    },
    byRoute: routes,
    byTenant: tenants,
  };
}

function sortObject(object) {
  return Object.fromEntries(Object.entries(object).sort(([left], [right]) => left.localeCompare(right)));
}

function evaluate(config, measurement, harness) {
  const checks = [];
  const add = (name, actual, target, unit, comparator) => {
    const status =
      actual === null || actual === undefined
        ? "no-data"
        : comparator(actual, target)
          ? "pass"
          : "fail";
    checks.push({ name, actual, target, unit, status });
  };
  for (const className of LATENCY_CLASSES) {
    const envelope = config.thresholds.latencyMs[className];
    const latency = measurement.latencyMs.byClass[className];
    add(`latency.${className}.p95`, latency.p95, envelope.p95, "ms", (actual, target) => actual <= target);
    add(`latency.${className}.p99`, latency.p99, envelope.p99, "ms", (actual, target) => actual <= target);
  }
  add(
    "throughput.completedRps",
    measurement.completedRps,
    config.thresholds.completedRpsFloor,
    "req/s",
    (actual, target) => actual >= target,
  );
  add("errors.rate", measurement.errorRate, config.thresholds.errorRateMax, "ratio", (actual, target) => actual <= target);
  add(
    "errors.server",
    measurement.serverErrors,
    config.thresholds.maxServerErrors,
    "responses",
    (actual, target) => actual <= target,
  );

  const failures = checks.filter((check) => check.status === "fail");
  const noData = checks.filter((check) => check.status === "no-data");
  const throughputFailed = failures.some((check) => check.name === "throughput.completedRps");
  let verdict = "pass";
  if (failures.length > 0) {
    verdict = throughputFailed && harness.eventLoopDelayMs.p95 !== null && harness.eventLoopDelayMs.p95 >= 50
      ? "harness-limited"
      : "fail";
  } else if (noData.length > 0) {
    verdict = "incomplete";
  }
  const warnings = [...(config.warnings ?? [])];
  if (measurement.clientErrors > 0) {
    warnings.push(
      `${measurement.clientErrors} client error(s) (4xx). The seeded key/route state is probably incomplete; ` +
        "these are not counted in the error-rate criterion.",
    );
  }
  if (measurement.timeouts > 0) {
    warnings.push(`${measurement.timeouts} request(s) hit the harness timeout.`);
  }
  return { verdict, checks, warnings };
}

async function api(config, tenant, method, path, { body, timeoutMs = 15_000 } = {}) {
  const headers = {
    "x-appwrite-project": tenant.project,
    "x-appwrite-key": tenant.key,
    accept: "application/json",
    "user-agent": "fullboard-load/1",
  };
  if (body !== undefined) headers["content-type"] = "application/json";
  const response = await fetch(config.origin + path, {
    method,
    headers,
    body,
    signal: AbortSignal.timeout(timeoutMs),
  });
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  return { status: response.status, text, json };
}

function describeFailure(response) {
  const type = response.json?.type ? ` type=${response.json.type}` : "";
  const message = response.json?.message ? ` message=${response.json.message}` : "";
  return `HTTP ${response.status}${type}${message}`;
}

async function probeTenant(config, tenant, runToken) {
  const checks = [];
  const probe = async (label, method, path, body, expected) => {
    const response = await api(config, tenant, method, path, { body });
    checks.push({ label, status: response.status, expected });
    if (response.status !== expected) {
      throw new ConfigError(
        `${tenant.project} probe ${label} failed: expected ${expected}, got ${describeFailure(response)}`,
      );
    }
    return response;
  };

  await probe("health", "GET", "/v1/health", undefined, 200);
  await probe("records-list", "GET", `/v1/databases/${config.database}/collections/${config.collection}/documents`, undefined, 200);
  await probe("messaging-list", "GET", "/v1/messaging/messages", undefined, 200);
  const fileList = await probe(
    "storage-list",
    "GET",
    `/v1/storage/buckets/${config.bucket}/files?queries[]=${encodeURIComponent(
      JSON.stringify({ method: "limit", values: [100] }),
    )}`,
    undefined,
    200,
  );

  const documentId = `probe-${runToken}-${tenant.project}`.slice(0, 36);
  const created = await probe(
    "records-create",
    "POST",
    `/v1/databases/${config.database}/collections/${config.collection}/documents`,
    JSON.stringify({
      documentId,
      data: { title: "Load probe", ordinal: 0, tag: "alpha", note: "probe" },
    }),
    201,
  );
  if (!created.json?.$id) {
    throw new ConfigError(`${tenant.project} probe records-create returned no $id`);
  }
  const deleted = await api(
    config,
    tenant,
    "DELETE",
    `/v1/databases/${config.database}/collections/${config.collection}/documents/${documentId}`,
  );
  if (deleted.status !== 204) {
    throw new ConfigError(
      `${tenant.project} probe records-delete failed: expected 204, got ${describeFailure(deleted)}`,
    );
  }

  const files = (Array.isArray(fileList.json?.files) ? fileList.json.files : [])
    .map((file) => file?.$id)
    .filter((id) => typeof id === "string");
  const merged = [...new Set([...files, ...tenant.files])];
  if (merged.length === 0) {
    throw new ConfigError(
      `${tenant.project} has no storage files. Run seed.mjs --upload against this state, pass --manifest, ` +
        "or pass --file-id.",
    );
  }
  return { files: merged, checks };
}

class JsonlWriter {
  constructor(path) {
    this.stream = createWriteStream(path, { flags: "w" });
    this.lines = [];
    this.chain = Promise.resolve();
    this.error = null;
    this.stream.on("error", (error) => {
      this.error = error;
    });
  }

  write(record) {
    if (this.error) return Promise.reject(this.error);
    this.lines.push(JSON.stringify(record));
    if (this.lines.length >= 512) return this.flush();
    return Promise.resolve();
  }

  flush() {
    if (this.error) return Promise.reject(this.error);
    if (this.lines.length === 0) return this.chain;
    const chunk = this.lines.join("\n") + "\n";
    this.lines = [];
    this.chain = this.chain.then(
      () =>
        new Promise((resolvePromise, rejectPromise) => {
          if (this.error) return rejectPromise(this.error);
          const written = this.stream.write(chunk);
          if (written) return resolvePromise();
          const onDrain = () => {
            this.stream.off("error", onError);
            resolvePromise();
          };
          const onError = (error) => {
            this.stream.off("drain", onDrain);
            rejectPromise(error);
          };
          this.stream.once("drain", onDrain);
          this.stream.once("error", onError);
        }),
    );
    return this.chain;
  }

  async close() {
    await this.flush();
    await new Promise((resolvePromise, rejectPromise) => {
      this.stream.end(resolvePromise);
      this.stream.once("error", rejectPromise);
    });
  }
}

async function runPhase(config, tenants, routePicker, tenantPicker, options) {
  const stats = createStats(tenants);
  const durationMs = options.durationSeconds > 0 ? options.durationSeconds * 1000 : Number.POSITIVE_INFINITY;
  const deadline = Number.isFinite(durationMs) ? performance.now() + durationMs : Number.POSITIVE_INFINITY;
  const phaseStart = performance.now();
  let startedCount = 0;
  let stopped = false;
  let timer = null;
  if (Number.isFinite(durationMs)) {
    timer = setTimeout(() => {
      stopped = true;
    }, durationMs);
  }

  const workers = Array.from({ length: config.concurrency }, async (_, slot) => {
    while (!stopped) {
      if (options.iterations !== null && startedCount >= options.iterations) break;
      if (performance.now() >= deadline) break;
      const index = startedCount;
      startedCount += 1;
      const rng = mulberry32((config.seed ^ Math.imul(index + 1, 2654435761) ^ (slot << 16)) >>> 0);
      const tenant = pickWeighted(tenantPicker, rng()).tenant;
      const routeName = pickWeighted(routePicker, rng()).name;
      const route = options.routeMap[routeName];
      const context = {
        config,
        tenant,
        route,
        method: route.method,
        index,
        phase: options.phase,
        runToken: options.runToken,
        perfId: `${options.runToken}-${options.phase}-${index}`,
        rng,
      };
      context.path = routePath(routeName, context);
      context.body = routeBody(routeName, context);
      const result = await execute(context);
      recordResult(stats, result);
      if (options.writer) {
        await options.writer.write({
          run: config.runId,
          seq: result.seq,
          phase: options.phase,
          perfId: result.perfId,
          recordId: result.recordId,
          tenant: result.tenant,
          route: result.route,
          class: result.class,
          method: result.method,
          path: result.path,
          status: result.status,
          outcome:
            result.error === "timeout"
              ? "timeout"
              : result.error
                ? "network"
                : result.status >= 500
                  ? "server"
                  : result.status === 429
                    ? "rate"
                    : result.status >= 400
                      ? "client"
                      : result.status >= 200 && result.status < 300
                        ? "success"
                        : "client",
          ms: result.ms,
          bytes: result.bytes,
          errorType: result.errorType,
          at: Date.now(),
        });
      }
      if (config.thinkMs > 0) {
        await new Promise((resolvePromise) => setTimeout(resolvePromise, config.thinkMs));
      }
    }
  });
  await Promise.all(workers);
  if (timer) clearTimeout(timer);
  return finalizeStats(stats, (performance.now() - phaseStart) / 1000);
}

function harnessInfo() {
  return {
    node: process.version,
    platform: process.platform,
    arch: process.arch,
    cpus: typeof process.availableParallelism === "function" ? process.availableParallelism() : null,
    pid: process.pid,
    rssBytes: process.memoryUsage().rss,
  };
}

function eventLoopSummary(histogram) {
  if (!histogram) return { p50: null, p95: null, p99: null, max: null, mean: null };
  const toMs = (nanoseconds) => round(nanoseconds / 1e6);
  return {
    p50: toMs(histogram.percentile(50)),
    p95: toMs(histogram.percentile(95)),
    p99: toMs(histogram.percentile(99)),
    max: toMs(histogram.max),
    mean: toMs(histogram.mean),
  };
}

function renderMarkdown(config, summary) {
  const lines = [];
  const latencyRows = LATENCY_CLASSES.map((className) => {
    const latency = summary.measurement.latencyMs.byClass[className];
    const envelope = config.thresholds.latencyMs[className];
    const p95 = summary.evaluation.checks.find((check) => check.name === `latency.${className}.p95`);
    const p99 = summary.evaluation.checks.find((check) => check.name === `latency.${className}.p99`);
    return `| ${className} | ${latency.count} | ${latency.p50 ?? "-"} | ${latency.p95 ?? "-"} | ${latency.p99 ?? "-"} | ${envelope.p95} / ${envelope.p99} | ${p95?.status ?? "-"} / ${p99?.status ?? "-"} |`;
  });
  const routeRows = Object.entries(summary.measurement.byRoute).map(
    ([name, route]) =>
      `| ${name} | ${route.class} | ${route.attempted} | ${route.success} | ${route.serverErrors} | ${route.latencyMs.p50 ?? "-"} | ${route.latencyMs.p95 ?? "-"} | ${route.latencyMs.p99 ?? "-"} |`,
  );
  const tenantRows = Object.entries(summary.measurement.byTenant).map(
    ([project, tenant]) =>
      `| ${project} | ${tenant.attempted} | ${tenant.success} | ${tenant.serverErrors + tenant.networkErrors + tenant.rateLimited} | ${tenant.latencyMs.p95 ?? "-"} | ${tenant.latencyMs.p99 ?? "-"} | ${tenant.latencyByClass.R.p95 ?? "-"} / ${tenant.latencyByClass.W.p95 ?? "-"} |`,
  );
  const checkRows = summary.evaluation.checks.map(
    (check) =>
      `| ${check.name} | ${check.actual ?? "-"} | ${check.target} | ${check.unit} | ${check.status} |`,
  );
  const statusRows = Object.entries(summary.measurement.statuses).map(
    ([status, count]) => `| ${status} | ${count} |`,
  );

  lines.push(`# Local load run — ${config.profile}`);
  lines.push("");
  lines.push(`> Generated by \`crates/fullboard/migration/fixtures/load/load.mjs\`. Do not edit by hand.`);
  lines.push("");
  lines.push(`- **Run id:** \`${summary.runId}\``);
  lines.push(`- **Verdict:** **${summary.evaluation.verdict}**`);
  lines.push(`- **Origin:** \`${config.origin}\``);
  lines.push(`- **Started:** ${summary.startedAt}`);
  lines.push(`- **Measured window:** ${summary.measurement.seconds} s (${config.iterations === null ? `requested ${config.durationSeconds} s` : `requested ${config.iterations} iteration(s)`}${config.iterations !== null && config.durationSeconds > 0 ? ` or ${config.durationSeconds} s, whichever first` : ""}); warmup ${config.warmupSeconds} s`);
  lines.push(`- **Concurrency:** ${config.concurrency} fixed client(s), think time ${config.thinkMs} ms`);
  lines.push(`- **Tenants:** ${config.tenants.map((tenant) => `\`${tenant.project}\``).join(", ")}`);
  lines.push(`- **Resources:** database \`${config.database}\`, collection \`${config.collection}\`, bucket \`${config.bucket}\`, ${summary.resources.fileCount} file(s)`);
  lines.push(`- **Seed:** ${config.seed}; route mix ${summary.routeMix.map((route) => `${route.name} ${route.share}%`).join(", ")}`);
  lines.push("");
  lines.push("## Diagnostic envelope");
  lines.push("");
  lines.push("These are local regression budgets from `docs/performance.md` §6.2, not SLOs.");
  lines.push("");
  lines.push("| Check | Actual | Target | Unit | Status |");
  lines.push("|---|---:|---:|---|---|");
  lines.push(...checkRows);
  lines.push("");
  lines.push("## Throughput and errors");
  lines.push("");
  lines.push("| Metric | Value |");
  lines.push("|---|---:|");
  lines.push(`| Attempted | ${summary.measurement.attempted} |`);
  lines.push(`| Completed | ${summary.measurement.completed} |`);
  lines.push(`| Successful (2xx) | ${summary.measurement.success} |`);
  lines.push(`| Client errors (4xx) | ${summary.measurement.clientErrors} |`);
  lines.push(`| Rate limited (429) | ${summary.measurement.rateLimited} |`);
  lines.push(`| Server errors (5xx) | ${summary.measurement.serverErrors} |`);
  lines.push(`| Network errors / timeouts | ${summary.measurement.networkErrors} / ${summary.measurement.timeouts} |`);
  lines.push(`| Error rate (5xx + 429 + network / attempted) | ${(summary.measurement.errorRate * 100).toFixed(4)}% |`);
  lines.push(`| Completed throughput | ${summary.measurement.completedRps} req/s |`);
  lines.push(`| Write throughput | ${summary.measurement.writeRps} req/s |`);
  lines.push(`| Download throughput | ${(summary.measurement.downloadBytesPerSecond / 1024 / 1024).toFixed(2)} MiB/s |`);
  lines.push("");
  lines.push("## Latency by class");
  lines.push("");
  lines.push("| Class | Successes | p50 ms | p95 ms | p99 ms | Envelope p95 / p99 | Status p95 / p99 |");
  lines.push("|---|---:|---:|---:|---:|---|---|");
  lines.push(...latencyRows);
  lines.push("");
  lines.push("## Latency by route");
  lines.push("");
  lines.push("| Route | Class | Attempted | Success | 5xx | p50 ms | p95 ms | p99 ms |");
  lines.push("|---|---|---:|---:|---:|---:|---:|---:|");
  lines.push(...routeRows);
  lines.push("");
  lines.push("## Tenants");
  lines.push("");
  lines.push("| Tenant | Attempted | Success | Errors | p95 ms | p99 ms | p95 R / W |");
  lines.push("|---|---:|---:|---:|---:|---:|---|");
  lines.push(...tenantRows);
  lines.push("");
  lines.push("## Status distribution");
  lines.push("");
  lines.push("| Status | Count |");
  lines.push("|---|---:|");
  lines.push(...statusRows);
  lines.push("");
  if (summary.evaluation.warnings.length > 0) {
    lines.push("## Warnings");
    lines.push("");
    for (const warning of summary.evaluation.warnings) lines.push(`- ${warning}`);
    lines.push("");
  }
  lines.push("## Limits");
  lines.push("");
  lines.push("- Loopback HTTP only: no TLS, edge RTT, HTTP/2/3, 524, 413 or WAF.");
  lines.push("- The harness measures client-observed latency, not billed CPU or Worker memory.");
  lines.push("- No D1/R2/DO/queue sampler runs in this harness; use `docs/performance.md` §5.5 for those observations.");
  lines.push("- External scenarios remain blocked; see `docs/load-run.md`.");
  lines.push("");
  return lines.join("\n");
}

async function writeOutputs(config, summary) {
  await mkdir(config.outDirectory, { recursive: true });
  const runPath = resolve(config.outDirectory, "run.json");
  const summaryPath = resolve(config.outDirectory, "summary.json");
  const reportPath = resolve(config.outDirectory, "report.md");
  const requestsPath = resolve(config.outDirectory, "requests.jsonl");
  const runRecord = {
    version: 1,
    runId: summary.runId,
    mode: "run",
    origin: config.origin,
    profile: config.profile,
    startedAt: summary.startedAt,
    finishedAt: summary.finishedAt,
    seed: config.seed,
    tenants: config.tenants.map((tenant) => ({
      project: tenant.project,
      keyDigest: createHash("sha256").update(tenant.key).digest("hex").slice(0, 12),
      files: tenant.files.length,
    })),
    resources: { database: config.database, collection: config.collection, bucket: config.bucket },
    bounds: {
      durationSeconds: config.durationSeconds,
      iterations: config.iterations,
      warmupSeconds: config.warmupSeconds,
      concurrency: config.concurrency,
      thinkMs: config.thinkMs,
      timeoutMs: config.timeoutMs,
    },
    routes: summary.routeMix,
    thresholds: config.thresholds,
    harness: summary.harness,
  };
  await writeFile(runPath, JSON.stringify(runRecord, null, 2) + "\n");
  await writeFile(summaryPath, JSON.stringify(summary, null, 2) + "\n");
  await writeFile(reportPath, renderMarkdown(config, summary) + "\n");
  return { runPath, summaryPath, reportPath, requestsPath };
}

async function dryRun(config) {
  const checks = [];
  const add = (name, status, detail) => checks.push({ name, status, detail });
  add("origin", "pass", config.origin);
  add("profile", "pass", config.profile);
  add("tenants", "pass", config.tenants.map((tenant) => tenant.project).join(", "));
  if (config.manifest) {
    try {
      await access(config.manifest);
      add("manifest", "pass", config.manifest);
    } catch {
      add("manifest", "fail", `not found: ${config.manifest}`);
    }
  } else {
    add("manifest", "skip", "no manifest; storage files are discovered through the API before warmup");
  }
  try {
    await access(config.seedScript);
    add("seedScript", "pass", config.seedScript);
  } catch {
    add("seedScript", "fail", `not found: ${config.seedScript}`);
  }
  try {
    await access(dirname(config.outDirectory));
    add("outputParent", "pass", dirname(config.outDirectory));
  } catch {
    add("outputParent", "skip", `${dirname(config.outDirectory)} does not exist yet; it will be created`);
  }
  const errors = checks.filter((check) => check.status === "fail").map((check) => `${check.name}: ${check.detail}`);
  const routeMix = config.routePicker.map((entry) => ({
    name: entry.name,
    class: { health: "R", "records-list": "R", "records-create": "W", "storage-download": "D1", "messaging-list": "R" }[entry.name],
    share: Math.round((entry.threshold - (config.routePicker[config.routePicker.indexOf(entry) - 1]?.threshold ?? 0)) * 1000) / 10,
    method: describeRoute(entry.name, config).method,
    path: describeRoute(entry.name, config).path,
  }));
  const report = {
    mode: "dry-run",
    trafficSent: false,
    valid: errors.length === 0,
    checkedAt: new Date().toISOString(),
    origin: config.origin,
    profile: config.profile,
    profileDescription: config.profileDescription,
    tenants: config.tenants.map((tenant) => ({
      project: tenant.project,
      keyLength: tenant.key.length,
      keyDigest: createHash("sha256").update(tenant.key).digest("hex").slice(0, 12),
      files: tenant.files.length,
    })),
    tenantShares: config.tenantShares,
    resources: { database: config.database, collection: config.collection, bucket: config.bucket },
    bounds: {
      durationSeconds: config.durationSeconds,
      iterations: config.iterations,
      warmupSeconds: config.warmupSeconds,
      concurrency: config.concurrency,
      thinkMs: config.thinkMs,
      timeoutMs: config.timeoutMs,
      seed: config.seed,
    },
    routeMix,
    thresholds: config.thresholds,
    outputDirectory: config.outDirectory,
    checks,
    warnings: config.warnings,
    errors,
  };
  process.stdout.write(JSON.stringify(report, null, 2) + "\n");
  return errors.length === 0 ? 0 : 1;
}

async function main() {
  const options = parseArguments(process.argv.slice(2));
  if (options.help) {
    process.stdout.write(usage() + "\n");
    return 0;
  }
  const catalog = await readJson(CATALOG_PATH, "profiles.json");
  let config;
  try {
    config = await buildConfig(options, catalog);
  } catch (error) {
    if (!(error instanceof ConfigError)) throw error;
    if (options.dryRun) {
      process.stdout.write(
        JSON.stringify({ mode: "dry-run", trafficSent: false, valid: false, errors: error.details }, null, 2) + "\n",
      );
      return 1;
    }
    process.stderr.write(`configuration error:\n- ${error.details.join("\n- ")}\n`);
    return 2;
  }
  if (config.help) {
    process.stdout.write(usage() + "\n");
    return 0;
  }
  if (config.dryRun) return dryRun(config);

  config.runId = `load-${new Date().toISOString().replace(/[:.]/g, "-")}-${randomUUID().slice(0, 8)}`;
  config.runToken = randomUUID().replace(/-/g, "").slice(0, 8);
  config.fileIds = options.fileIds;
  const requestsPath = resolve(config.outDirectory, "requests.jsonl");
  try {
    await access(requestsPath);
    if (!config.force) {
      throw new ConfigError(
        `refusing to overwrite ${requestsPath}; choose another --out or pass --force`,
      );
    }
  } catch (error) {
    if (error instanceof ConfigError) throw error;
  }

  const routeMap = Object.fromEntries(
    REQUIRED_ROUTES.map((name) => [
      name,
      {
        name,
        class: { health: "R", "records-list": "R", "records-create": "W", "storage-download": "D1", "messaging-list": "R" }[name],
        method: describeRoute(name, config).method,
      },
    ]),
  );
  const tenantPicker = normalizeWeights(
    config.tenants.map((tenant, index) => ({ tenant, weight: config.tenantShares[index] })),
  );

  process.stderr.write(`probing ${config.origin} for ${config.tenants.length} tenant(s)...\n`);
  const probeResults = [];
  for (const tenant of config.tenants) {
    const result = await probeTenant(config, tenant, config.runToken);
    tenant.files = result.files;
    probeResults.push({ project: tenant.project, files: result.files.length });
    process.stderr.write(`  ${tenant.project}: ${result.files.length} storage file(s)\n`);
  }
  config.fileIds = config.tenants.flatMap((tenant) => tenant.files);
  if (config.fileIds.length === 0) {
    throw new ConfigError("no storage file IDs are available after probing");
  }

  await mkdir(config.outDirectory, { recursive: true });
  const startedAt = new Date().toISOString();
  const warmup =
    config.warmupSeconds > 0
      ? await runPhase(config, config.tenants, config.routePicker, tenantPicker, {
          durationSeconds: config.warmupSeconds,
          iterations: null,
          phase: "warmup",
          routeMap,
          runToken: config.runToken,
          writer: null,
        })
      : null;
  if (warmup && warmup.attempted > 0 && warmup.success === 0) {
    throw new ConfigError(
      `warmup sent ${warmup.attempted} request(s) and none succeeded; statuses: ${JSON.stringify(warmup.statuses)}`,
    );
  }
  if (warmup) {
    process.stderr.write(
      `warmup: ${warmup.attempted} request(s), ${warmup.completedRps} req/s, ${(warmup.errorRate * 100).toFixed(3)}% error rate\n`,
    );
  }

  const writer = new JsonlWriter(requestsPath);
  const histogram = monitorEventLoopDelay({ resolution: 20 });
  histogram.enable();
  let measurement;
  try {
    measurement = await runPhase(config, config.tenants, config.routePicker, tenantPicker, {
      durationSeconds: config.durationSeconds,
      iterations: config.iterations,
      phase: "measure",
      routeMap,
      runToken: config.runToken,
      writer,
    });
  } finally {
    histogram.disable();
    await writer.close();
  }

  const eventLoopDelayMs = eventLoopSummary(histogram);
  const harness = {
    ...harnessInfo(),
    eventLoopDelayMs,
    eventLoopSaturated: eventLoopDelayMs.p95 !== null && eventLoopDelayMs.p95 >= 50,
  };
  const evaluation = evaluate(config, measurement, harness);
  const summary = {
    version: 1,
    runId: config.runId,
    profile: config.profile,
    origin: config.origin,
    startedAt,
    finishedAt: new Date().toISOString(),
    seed: config.seed,
    routeMix: config.routePicker.map((entry, index) => ({
      name: entry.name,
      share:
        Math.round(
          (entry.threshold - (config.routePicker[index - 1]?.threshold ?? 0)) * 1000,
        ) / 10,
    })),
    resources: {
      database: config.database,
      collection: config.collection,
      bucket: config.bucket,
      fileCount: config.fileIds.length,
    },
    probes: probeResults,
    warmup,
    measurement,
    harness,
    evaluation,
  };
  const paths = await writeOutputs(config, summary);
  process.stdout.write(
    `run ${summary.runId}: ${evaluation.verdict} — ` +
      `${summary.measurement.completedRps} req/s, error rate ${(summary.measurement.errorRate * 100).toFixed(3)}%, ` +
      `p95 R/W/D1 ${summary.measurement.latencyMs.byClass.R.p95 ?? "-"}/${summary.measurement.latencyMs.byClass.W.p95 ?? "-"}/${summary.measurement.latencyMs.byClass.D1.p95 ?? "-"} ms\n`,
  );
  process.stdout.write(`summary: ${paths.summaryPath}\nreport: ${paths.reportPath}\nrequests: ${paths.requestsPath}\n`);
  if (evaluation.verdict === "harness-limited") return 3;
  if (evaluation.verdict === "pass") return 0;
  return 1;
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((error) => {
    if (error instanceof ConfigError) {
      process.stderr.write(`error: ${error.message}\n`);
    } else {
      process.stderr.write(`unexpected error: ${error?.stack ?? error}\n`);
    }
    process.exitCode = 2;
  });