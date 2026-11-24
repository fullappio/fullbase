// Runtime and descriptor catalog proof.
//
// Exercises `/v1/functions/runtimes`, `/v1/sites/frameworks` and both
// specifications routes against the pinned `runtime_catalog.jsonl` generated
// from `appwrite/php-runtimes` (composer.lock 0.20.7, commit
// d2da6695c9f9150a59386479777bd80e24485647, sha256 68b8b3e7...). The proof pins:
//
//   * the reference descriptor shape, order and count;
//   * the architecture profile, including host spellings such as `aarch64`;
//   * deprecated and sites-only entries staying visible, like `getAll()`;
//   * the historical `_APP_FUNCTIONS_RUNTIMES` ID allowlist and `total`;
//   * the absence of a `/v1/sites/runtimes` route in the reference;
//   * framework allowlist fallback and plan-less specification limits.
//
// Run after building the Worker and applying the migrations in a fresh local
// state (see the RFC "campagne finale"):
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-runtimes-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-runtimes-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/runtimes-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-runtimes-state/v3

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node runtimes-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "runtime-proof";
const key = "standard_synthetic_runtime_proof";
const catalog = readFileSync(new URL("../../runtime_catalog.jsonl", import.meta.url), "utf8")
  .trimEnd()
  .split("\n")
  .map((line) => JSON.parse(line));
const descriptors = ["$id", "key", "name", "version", "base", "image", "logo", "supports"];
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "runtime-proof:" + scenario, status: "passed" });

// Anchors from the pinned declaration order: `Runtimes::getAll()` reverses each
// family and the merged list, which leaves the source order intact.
assert.deepEqual(
  catalog.slice(0, 3).map((runtime) => runtime["$id"]),
  ["node-14.5", "node-16.0", "node-18.0"],
);
assert.equal(catalog.at(-1)["$id"], "flutter-3.47");
assert.deepEqual(
  catalog.filter((runtime) => runtime.key === "rust").map((runtime) => runtime["$id"]),
  ["rust-1.83", "rust-1.99"],
);

function options(bindings) {
  return convertV4MiniflareOptions({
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
    queueProducers: { EVENTS: "runtime-proof-events" },
    queueConsumers: { "runtime-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", APP_STORAGE_ANTIVIRUS: "disabled", ...bindings },
  });
}

async function boot(bindings = {}) {
  const runtime = new Miniflare(options(bindings));
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

function client(runtime) {
  return async function request(path) {
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method: "GET",
      headers: { "x-appwrite-project": project, "x-appwrite-key": key },
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
}

async function seed(db) {
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest, JSON.stringify(["functions.read", "sites.read"])),
  ]);
}

async function withRuntime(bindings, body) {
  const { runtime, db } = await boot(bindings);
  try {
    const table = await db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'platform_projects'")
      .first();
    if (!table) {
      throw new Error("D1 state has no platform schema; apply the migrations first (see the header)");
    }
    await seed(db);
    return await body(client(runtime), db);
  } finally {
    await runtime.dispose();
  }
}

function expectedFor(architecture) {
  return catalog.filter((runtime) => runtime.supports.includes(architecture)).map((runtime) => runtime["$id"]);
}

await withRuntime({}, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.deepEqual(Object.keys(response.body), ["total", "runtimes"]);
  assert.equal(response.body.total, catalog.length);
  assert.equal(response.body.runtimes.length, catalog.length);

  // Exact reference descriptors, in the pinned catalog order. The response model
  // drops `startCommand`, `services` and `deprecated`, so those never leak here.
  for (const [index, runtime] of response.body.runtimes.entries()) {
    assert.deepEqual(Object.keys(runtime), descriptors, `descriptor keys at index ${index}`);
    assert.deepEqual(runtime, catalog[index], `descriptor at index ${index}`);
  }
  assert.deepEqual(
    response.body.runtimes.map((runtime) => runtime["$id"]),
    catalog.map((runtime) => runtime["$id"]),
  );
  passed("descriptors_match_pinned_catalog_in_order");

  const deprecated = response.body.runtimes.find((runtime) => runtime["$id"] === "node-14.5");
  assert.ok(deprecated, "deprecated node-14.5 remains visible");
  assert.equal(deprecated.name, "Node.js");
  assert.equal(deprecated.version, "14.5");
  assert.equal(deprecated.base, "node:14.5.0-alpine3.12");
  assert.equal(deprecated.image, "openruntimes/node:v5-14.5");
  assert.equal("deprecated" in deprecated, false);
  const sitesOnly = response.body.runtimes.find((runtime) => runtime["$id"] === "flutter-3.47");
  assert.ok(sitesOnly, "sites-only flutter-3.47 remains visible to the reference list");
  assert.equal("services" in sitesOnly, false);
  // The Rust runtime has no executor on the Worker target yet, but hiding it
  // would diverge from `getAll()`; execution support is tracked per runtime.
  assert.ok(response.body.runtimes.some((runtime) => runtime["$id"] === "rust-1.99"));
  passed("deprecated_and_sites_only_entries_stay_visible");

  const withoutTotal = await request("/v1/functions/runtimes?total=false");
  assert.equal(withoutTotal.status, 200);
  assert.equal(withoutTotal.body.total, 0);
  assert.deepEqual(withoutTotal.body.runtimes, response.body.runtimes);
  passed("total_false_keeps_the_list");

  const invalidTotal = await request("/v1/functions/runtimes?total=maybe");
  assert.equal(invalidTotal.status, 400);
  assert.equal(invalidTotal.body.type, "general_argument_invalid");
  assert.equal(invalidTotal.body.message, "Invalid `total` param: Value must be a valid boolean");
  passed("invalid_total_is_rejected");

  // The reference router has no `/v1/sites/runtimes`; the path falls through to
  // `GET /v1/sites/:siteId` with `siteId=runtimes`.
  const siteRuntimes = await request("/v1/sites/runtimes");
  assert.equal(siteRuntimes.status, 404);
  assert.equal(siteRuntimes.body.type, "site_not_found");
  passed("sites_runtimes_route_is_absent");
});

await withRuntime({ _APP_FUNCTIONS_RUNTIMES: "rust-1.99,inconnu,node-24" }, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 2);
  assert.deepEqual(
    response.body.runtimes.map((runtime) => runtime["$id"]),
    ["node-24", "rust-1.99"],
  );
  passed("allowlist_filters_in_catalog_order");
});

await withRuntime({ _APP_FUNCTIONS_RUNTIMES: "inconnu" }, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, 0);
  assert.deepEqual(response.body.runtimes, []);
  passed("unknown_runtime_matches_nothing");
});

await withRuntime({ _APP_FUNCTIONS_RUNTIMES: "0" }, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.equal(response.body.total, catalog.length);
  passed("zero_value_does_not_filter_everything");
});

await withRuntime({ APP_RUNTIME_ARCH: "armv7" }, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.deepEqual(
    response.body.runtimes.map((runtime) => runtime["$id"]),
    expectedFor("armv7"),
  );
  assert.ok(!response.body.runtimes.some((runtime) => runtime["$id"] === "node-25"));
  assert.ok(!response.body.runtimes.some((runtime) => runtime["$id"] === "flutter-3.47"));
  assert.ok(response.body.runtimes.some((runtime) => runtime["$id"] === "node-14.5"));
  passed("armv7_architecture_filter");
});

// `php_uname('m')` reports `aarch64`; `System::getArchEnum()` reduces it to
// `arm64` before the supports check, and the Worker profile accepts the same
// spelling.
await withRuntime({ APP_RUNTIME_ARCH: "aarch64" }, async (request) => {
  const response = await request("/v1/functions/runtimes");
  assert.equal(response.status, 200);
  assert.deepEqual(
    response.body.runtimes.map((runtime) => runtime["$id"]),
    expectedFor("arm64"),
  );
  assert.ok(!response.body.runtimes.some((runtime) => runtime["$id"] === "deno-1.21"));
  assert.ok(response.body.runtimes.some((runtime) => runtime["$id"] === "node-25"));
  passed("host_architecture_spelling_filters_like_the_reference");
});

await withRuntime(
  {
    _APP_SITES_RUNTIMES: "node-24",
    _APP_COMPUTE_CPUS: "1",
    _APP_COMPUTE_MEMORY: "1024",
  },
  async (request) => {
    const frameworks = await request("/v1/sites/frameworks");
    assert.equal(frameworks.status, 200);
    assert.deepEqual(Object.keys(frameworks.body), ["total", "frameworks"]);
    assert.equal(frameworks.body.total, 14);
    assert.deepEqual(
      frameworks.body.frameworks.map((framework) => framework.key),
      [
        "analog",
        "angular",
        "nextjs",
        "react",
        "nuxt",
        "vue",
        "sveltekit",
        "astro",
        "tanstack-start",
        "remix",
        "lynx",
        "react-native",
        "vite",
        "other",
      ],
    );
    assert.equal(frameworks.body.frameworks[0].key, "analog");
    assert.equal(frameworks.body.frameworks[0].buildRuntime, "node-24");
    assert.deepEqual(frameworks.body.frameworks[0].runtimes, ["node-24"]);
    assert.equal(frameworks.body.frameworks[0].adapters[0].key, "ssr");
    assert.equal(frameworks.body.frameworks[0].adapters[0].fallbackFile, null);
    assert.equal(frameworks.body.frameworks[0].adapters[1].fallbackFile, "index.html");
    assert.equal(frameworks.body.frameworks.at(-1).key, "other");
    passed("framework_allowlist_aligns_the_build_runtime");

    const withoutTotal = await request("/v1/sites/frameworks?total=false");
    assert.equal(withoutTotal.status, 200);
    assert.equal(withoutTotal.body.total, 0);
    assert.deepEqual(withoutTotal.body.frameworks, frameworks.body.frameworks);
    passed("framework_total_false_keeps_the_list");

    for (const path of ["/v1/functions/specifications?type=builds", "/v1/sites/specifications?type=builds"]) {
      const specifications = await request(path);
      assert.equal(specifications.status, 200);
      assert.equal(specifications.body.total, 3);
      assert.deepEqual(
        specifications.body.specifications.map((specification) => specification.slug),
        ["s-0.5vcpu-512mb", "s-1vcpu-512mb", "s-1vcpu-1gb"],
      );
      assert.equal(specifications.body.specifications[0].cpus, 0.5);
      assert.equal(specifications.body.specifications[0].memory, 512);
      assert.equal(specifications.body.specifications[1].cpus, 1);
      assert.ok(specifications.body.specifications.every((specification) => specification.enabled === true));
    }
    passed("specifications_respect_host_limits");

    const invalidType = await request("/v1/functions/specifications?type=other");
    assert.equal(invalidType.status, 400);
    assert.equal(invalidType.body.type, "general_argument_invalid");
    passed("specification_type_is_validated");
  },
);

await withRuntime({ _APP_SITES_RUNTIMES: "inconnu" }, async (request) => {
  const frameworks = await request("/v1/sites/frameworks");
  assert.equal(frameworks.status, 200);
  assert.equal(frameworks.body.total, 0);
  assert.deepEqual(frameworks.body.frameworks, []);
  passed("unknown_sites_runtime_drops_every_framework");
});

process.stdout.write(
  JSON.stringify({ suite: "runtimes-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
);