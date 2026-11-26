// Record upsert and staged numeric reference proof.
//
// Replays the two HTTP manifests `scenarios/record-upserts.json` and
// `scenarios/database-transaction-operators.json` in order against the Worker, on a D1 seeded by
// the real importers from the same fixtures the A/B seed plan loads, and asserts every
// scenario's expected status, `expect_json` and `expect_json_from_capture`. Five scenarios also
// get the full reference body, derived from the frozen reference (f5ceb0b9) and its pinned
// utopia-php/database 10.1.4:
//
//   * record_upsert_row_missing_required_column: `Database::upsert()` keeps only the stored
//     *optional* attributes (`$old->getAttribute($declared->key, $declared->default)` for
//     `! $declared->required`), so `{"permissions": []}` on a row whose required `tag` is
//     non-null fails `Structure`: 400 `row_invalid_structure`,
//     `Invalid document structure: Missing required attribute "tag"`.
//   * record_upsert_editor_cannot_grant_another_role: the 401 message prints
//     `Authorization::getRoles()` in insertion order, `any` (app/http.php), the request role
//     `users`, then `User::getRoles()` (app/controllers/shared/api.php).
//   * record_upsert_vector_invalid_dimensions_on_update: `Structure` wraps
//     `Validator\Vector::getDescription()`.
//   * record_upsert_documents_permissions_only_create: a new document with no attribute and
//     `[]` permissions changes nothing against the empty stored document, `upsert()` drops it
//     before any check, nothing is written, and Appwrite answers the missing document read back
//     through `Model\Document::filter()` as `{}`. The manifest's `/$id` and `/$permissions`
//     expectations cannot hold on the reference; this proof asserts the reference body instead
//     and reports the manifest finding.
//   * tx_ops_legacy_ordered_later_numeric_operation: a staged `Attribute/Decrement.php`
//     answers its mock document `{$id, $collectionId, $databaseId, <attribute>: <value>}`
//     after the model filter adds `$sequence`, `$createdAt` and `$updatedAt` as "": there is no
//     `$permissions` (nor `eventAt`).
//
// Prerequisites: a built Worker bundle and the `fullboard-migration` host binary.
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   cargo +1.99.1 build --locked --offline -p fullboard-migration
//   rm -rf /tmp/fullboard-record-upsert-reference
//   node crates/fullboard/migration/fixtures/record-upsert-reference-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-record-upsert-reference target/debug/fullboard-migration
//
// The proof migrates the fresh state itself. It never talks to the reference: every assertion
// is the manifest contract or the reference source cited above.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, splitStatements } from "./worker-harness.mjs";

const [bundle, dataDirectory, importer] = process.argv.slice(2);
if (!bundle || !dataDirectory || !importer) {
  throw new Error(
    "Usage: node record-upsert-reference-proof.mjs <worker bundle directory> <local D1 persistence directory> <fullboard-migration binary>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const opensslKey = "record-upsert-reference-proof-openssl-key";

// The A/B seed plan entries the two manifests read (run-ab-parity.sh, seed-plan.txt).
const seeds = [
  ["projects-sql", "campaign-projects.json"],
  ["users-sql", "record-upserts-users.jsonl"],
  ["databases-sql", "bulk-records-databases.jsonl"],
  ["collections-sql", "database-transaction-operations-collections.jsonl"],
  ["collections-sql", "record-attribute-operators-collections.jsonl"],
  ["records-sql", "database-transaction-operations-records.jsonl"],
  ["records-sql", "record-upserts-records.jsonl"],
  ["records-sql", "record-attribute-operators-records.jsonl"],
];

const reference = {
  record_upsert_row_missing_required_column: (body) =>
    assert.deepEqual(stripVersion(body), {
      message: 'Invalid document structure: Missing required attribute "tag"',
      code: 400,
      type: "row_invalid_structure",
    }),
  record_upsert_editor_cannot_grant_another_role: (body) =>
    assert.deepEqual(stripVersion(body), {
      message:
        "Permissions must be one of: (any, users, user:upsert-editor, user:upsert-editor/verified, users/verified)",
      code: 401,
      type: "user_unauthorized",
    }),
  record_upsert_vector_invalid_dimensions_on_update: (body) =>
    assert.deepEqual(stripVersion(body), {
      message:
        'Invalid document structure: Attribute "embeddings" has invalid type. Value must be an array of 3 numeric values',
      code: 400,
      type: "document_invalid_structure",
    }),
  record_upsert_documents_permissions_only_create: (body) => assert.deepEqual(body, {}),
  tx_ops_legacy_ordered_later_numeric_operation: (body) =>
    assert.deepEqual(body, {
      $id: "operator-main",
      $collectionId: "operator-items",
      $databaseId: "bulk-legacy",
      $sequence: "",
      $createdAt: "",
      $updatedAt: "",
      count: 1,
    }),
};

// Manifest expectations the reference cannot meet (see the header); reported, not asserted.
const manifestFindings = {
  record_upsert_documents_permissions_only_create: ["/$id", "/$permissions"],
};

function stripVersion(body) {
  const { version: _version, ...rest } = body;
  return rest;
}

function pointer(value, path) {
  if (path === "") return value;
  let node = value;
  for (const raw of path.slice(1).split("/")) {
    const key = raw.replaceAll("~1", "/").replaceAll("~0", "~");
    if (node === null || typeof node !== "object" || !(key in node)) return undefined;
    node = node[key];
  }
  return node;
}

function setPointer(value, path, replacement) {
  const keys = path
    .slice(1)
    .split("/")
    .map((raw) => raw.replaceAll("~1", "/").replaceAll("~0", "~"));
  let node = value;
  for (const key of keys.slice(0, -1)) node = node[key];
  node[keys.at(-1)] = replacement;
}

const captured = (value) => (typeof value === "string" ? value : JSON.stringify(value));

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
    queueProducers: { EVENTS: "record-upsert-reference-events" },
    queueConsumers: { "record-upsert-reference-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_OPENSSL_KEY_V1: opensslKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
    },
  }),
);

const results = [];
let failed = 0;

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, resolve(here, "../../worker/migrations"));
  for (const [mode, fixture] of seeds) {
    const sql = execFileSync(importer, [mode], {
      input: readFileSync(resolve(here, fixture)),
      env: { ...process.env, _APP_OPENSSL_KEY_V1: opensslKey, _APP_OPENSSL_KEY_CURRENT: "1" },
      maxBuffer: 64 * 1024 * 1024,
    }).toString();
    for (const statement of splitStatements(sql)) {
      await db.prepare(statement).run();
    }
  }

  for (const manifest of ["record-upserts.json", "database-transaction-operators.json"]) {
    const { scenarios } = JSON.parse(readFileSync(resolve(here, "../scenarios", manifest), "utf8"));
    const captures = new Map();
    for (const scenario of scenarios) {
      const path = scenario.path.replace(/\{\{([^}]+)\}\}/g, (_, name) => {
        assert.ok(captures.has(name), `${scenario.id}: capture ${name}`);
        return captures.get(name);
      });
      const headers = { ...scenario.headers };
      const init = { method: scenario.method, headers };
      if (scenario.json_body !== undefined) {
        const body = structuredClone(scenario.json_body);
        for (const [target, name] of Object.entries(scenario.body_from_capture ?? {})) {
          assert.ok(captures.has(name), `${scenario.id}: capture ${name}`);
          setPointer(body, target, captures.get(name));
        }
        headers["content-type"] = "application/json";
        init.body = JSON.stringify(body);
      }
      const response = await runtime.dispatchFetch("http://127.0.0.1" + path, init);
      const text = await response.text();
      const body = text ? JSON.parse(text) : null;
      try {
        assert.equal(response.status, scenario.expected_status, `${scenario.id}: status (${text})`);
        const skipped = manifestFindings[scenario.id] ?? [];
        for (const [target, expected] of Object.entries(scenario.expect_json ?? {})) {
          if (skipped.includes(target)) continue;
          assert.deepEqual(pointer(body, target), expected, `${scenario.id}: ${target} (${text})`);
        }
        for (const [target, name] of Object.entries(scenario.expect_json_from_capture ?? {})) {
          assert.equal(captured(pointer(body, target)), captures.get(name), `${scenario.id}: ${target} from ${name}`);
        }
        reference[scenario.id]?.(body);
        for (const [name, source] of Object.entries(scenario.capture_json ?? {})) {
          const value = pointer(body, source);
          assert.ok(value !== undefined && value !== "", `${scenario.id}: capture ${name}`);
          captures.set(name, captured(value));
        }
        results.push({ id: `${manifest}:${scenario.id}`, status: "passed" });
      } catch (error) {
        failed += 1;
        results.push({ id: `${manifest}:${scenario.id}`, status: "failed", error: error.message.split("\n")[0] });
      }
    }
  }
} finally {
  await runtime.dispose();
}

const checked = Object.keys(reference);
for (const id of checked) {
  assert.ok(
    results.some((result) => result.id.endsWith(":" + id)),
    `reference scenario ${id} is still in its manifest`,
  );
}
for (const [id, pointers] of Object.entries(manifestFindings)) {
  console.log(`finding: ${id} expects ${pointers.join(", ")}, which the reference answer {} does not carry`);
}
console.log(
  JSON.stringify(
    {
      proof: "record-upsert-reference-proof",
      passed: results.filter((result) => result.status === "passed").length,
      failed,
      scenarios: results,
    },
    null,
    2,
  ),
);
if (failed > 0) process.exit(1);
