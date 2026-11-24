// Embeddings route proof.
//
// Exercises `POST /v1/embeddings/text` (`crates/fullboard/worker/src/embeddings.rs`)
// against a deterministic local provider. The Worker reaches the provider
// through `_APP_EMBEDDING_ENDPOINT`; Miniflare's `outboundService` answers it,
// so the proof needs no network, container or credential.
//
// Covered:
//
//   * a valid batch and the default model, with the exact provider payload;
//   * the `all-minilm` vector length and the reference response shape;
//   * an empty `texts` array (200, no provider call);
//   * missing, non-array, non-string and blank texts (400, no provider call);
//   * unknown and unsupported models (400, no provider call);
//   * a batch over `_APP_LIMIT_DATABASE_BATCH` (400, no provider call);
//   * the provider's `text_too_long` answer (400, index in the request);
//   * a partially failed chunk (200 with error entries) and every text
//     failing (503);
//   * an unreachable provider and a deployment with `_APP_EMBEDDING` off;
//   * guests, a key without `embeddings.write`, a key from another project and
//     an unsupported credential (401/501), plus project isolation;
//   * a non-POST method (404).
//
// Run after building the Worker and applying the migrations in a fresh local
// state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-embeddings-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-embeddings-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/embeddings-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-embeddings-state/v3

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node embeddings-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "embeddings-proof";
const otherProject = "embeddings-proof-other";
const key = "standard_synthetic_embeddings_proof";
const readKey = "standard_synthetic_embeddings_proof_read";
const otherKey = "standard_synthetic_embeddings_proof_other";
const providerKey = "synthetic-embeddings-provider-key";
const providerUrl = "http://embedding.test/embed";
const dimensions = { "nomic-embed-text": 768, "all-minilm": 384 };
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "embeddings-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};

const providerCalls = [];

/** Deterministic vectors so response assertions never depend on a model. */
function vector(model, offset) {
  const size = dimensions[model];
  return Array.from({ length: size }, (_, index) => ((offset + index) % 97) / 97);
}

function json(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

async function outbound(request) {
  const url = new URL(request.url);
  assert.equal(url.href, providerUrl, "the Worker used the configured endpoint");
  const payload = await request.json();
  const call = {
    url: request.url,
    method: request.method,
    headers: Object.fromEntries(request.headers),
    payload,
  };
  providerCalls.push(call);

  if (payload.texts.some((text) => text.includes("provider-unreachable"))) {
    throw new Error("provider unreachable");
  }
  if (payload.texts.some((text) => text.includes("provider-failure"))) {
    return json({ error: { type: "internal_error", message: "model failed" } }, 500);
  }
  const tooLong = payload.texts.findIndex((text) => text.includes("text-too-long"));
  if (tooLong !== -1) {
    return json(
      {
        error: { type: "text_too_long", message: "too long", index: tooLong, tokens: 9000, limit: 8192 },
      },
      400,
    );
  }
  return json({
    embeddings: payload.texts.map((_, index) => vector(payload.model, index)),
    tokens: payload.texts.length * 7,
    total_duration: 123456,
  });
}

function options(bindings, outboundService = outbound) {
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
    queueProducers: { EVENTS: "embeddings-proof-events" },
    queueConsumers: { "embeddings-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_EMBEDDING: "enabled",
      _APP_EMBEDDING_ENDPOINT: providerUrl,
      _APP_EMBEDDING_TIMEOUT: "5000",
      _APP_EMBEDDING_API_KEY: providerKey,
      // The reference's default is 100; raising it here lets a 101-text
      // request cover both provider chunks (100 + 5) and the partial-failure
      // shape without rejecting the request first.
      _APP_LIMIT_DATABASE_BATCH: "105",
      ...bindings,
    },
    ...(outboundService ? { outboundService } : {}),
  });
}

async function boot(bindings, outboundService) {
  const runtime = new Miniflare(options(bindings, outboundService));
  const db = await runtime.getD1Database("PLATFORM");
  return { runtime, db };
}

async function request(runtime, { projectId = project, credential = key, body, headers = {}, path = "/v1/embeddings/text", method = "POST" } = {}) {
  const values = { "x-appwrite-project": projectId, ...headers };
  if (credential !== null) {
    values["x-appwrite-key"] = credential;
  }
  if (body !== undefined) {
    values["content-type"] = "application/json";
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
    method,
    headers: values,
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null, text };
}

const digest = (value) => createHash("sha256").update(value).digest("hex");

async function seed(db) {
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  await db.batch([
    stmt("INSERT OR IGNORE INTO platform_projects(id) VALUES (?), (?)", project, otherProject),
    stmt(
      "INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES (?,?,?),(?,?,?),(?,?,?)",
      project, digest(key), '["embeddings.write"]',
      project, digest(readKey), '["databases.read"]',
      otherProject, digest(otherKey), '["embeddings.write"]',
    ),
  ]);
}

const noProviderCall = async (runtime, body, expected = 400) => {
  const before = providerCalls.length;
  const response = await request(runtime, { body });
  assert.equal(response.status, expected, response.text);
  assert.equal(providerCalls.length, before, "validation must not reach the provider");
  return response;
};

let runtime;
try {
  const main = await boot({});
  runtime = main.runtime;
  await seed(main.db);

  // Valid batch: the reference response shape, the provider payload, and the
  // provider credential that must never appear in a response.
  const texts = ["Appwrite helps developers build applications.", "Find documents with semantic search."];
  const before = providerCalls.length;
  const success = await request(runtime, { body: { model: "nomic-embed-text", texts } });
  assert.equal(success.status, 200, success.text);
  assert.equal(success.body.total, 2);
  assert.equal(success.body.embeddings.length, 2);
  for (const [index, result] of success.body.embeddings.entries()) {
    assert.deepEqual(Object.keys(result), ["model", "dimension", "embedding", "error"]);
    assert.equal(result.model, "nomic-embed-text");
    assert.equal(result.dimension, 768);
    assert.equal(result.error, "");
    assert.deepEqual(result.embedding, vector("nomic-embed-text", index));
  }
  assert.equal(success.body.tokens, undefined, "tokens stay out of the reference response");
  assert.equal(success.body.total_duration, undefined, "duration stays out of the reference response");
  assert.equal(providerCalls.length, before + 1);
  const call = providerCalls.at(-1);
  assert.equal(call.method, "POST");
  assert.deepEqual(call.payload, { model: "nomic-embed-text", texts });
  assert.equal(call.headers.authorization, "Bearer " + providerKey);
  assert.equal(call.headers["content-type"], "application/json");
  for (const secret of [providerKey, ...texts]) {
    assert.equal(success.text.includes(secret), false, "the response never echoes credentials or input texts");
  }
  passed("valid_batch_nomic");

  const defaulted = await request(runtime, { body: { texts: ["default model"] } });
  assert.equal(defaulted.status, 200, defaulted.text);
  assert.equal(defaulted.body.embeddings[0].model, "nomic-embed-text");
  assert.equal(providerCalls.at(-1).payload.model, "nomic-embed-text");
  assert.deepEqual(providerCalls.at(-1).payload.texts, ["default model"]);
  passed("default_model_is_nomic");

  const minilm = await request(runtime, { body: { model: "all-minilm", texts: ["small model"] } });
  assert.equal(minilm.status, 200, minilm.text);
  assert.equal(minilm.body.embeddings[0].model, "all-minilm");
  assert.equal(minilm.body.embeddings[0].dimension, 384);
  assert.deepEqual(minilm.body.embeddings[0].embedding, vector("all-minilm", 0));
  passed("all_minilm_dimension");

  // An empty array is valid in the reference: 200 with an empty list, and no
  // provider request.
  const emptyBefore = providerCalls.length;
  const empty = await request(runtime, { body: { texts: [] } });
  assert.equal(empty.status, 200, empty.text);
  assert.deepEqual(empty.body, { total: 0, embeddings: [] });
  assert.equal(providerCalls.length, emptyBefore);
  passed("empty_texts_no_provider_call");

  // Required texts, item type and blankness all answer the reference's
  // validator descriptions before the provider is called.
  const missing = await noProviderCall(runtime, {});
  assert.equal(missing.body.type, "general_argument_invalid");
  assert.equal(missing.body.message, 'Param "texts" is not optional.');
  const missingEmptyBody = await request(runtime, {});
  assert.equal(missingEmptyBody.status, 400, missingEmptyBody.text);
  assert.equal(missingEmptyBody.body.message, 'Param "texts" is not optional.');
  passed("missing_texts");

  const notArray = await noProviderCall(runtime, { texts: "hello" });
  assert.equal(
    notArray.body.message,
    "Invalid `texts` param: Value must a valid array no longer than 105 items and Value must be a valid string and at least 1 chars and not be blank",
  );
  const invalidItem = await noProviderCall(runtime, { texts: ["valid text", 123] });
  assert.equal(invalidItem.body.message, notArray.body.message);
  passed("invalid_texts");

  for (const blank of [[" "], ["\n\t"], ["\u00A0"], ["\u200B"], ["\u3000"], ["hello world", " "]]) {
    const response = await noProviderCall(runtime, { texts: blank });
    assert.equal(response.body.type, "general_argument_invalid");
  }
  passed("blank_texts");

  for (const model of ["nonexistent-model", "embedding-gemma", "bge-small"]) {
    const response = await noProviderCall(runtime, { model, texts: ["hello"] });
    assert.equal(response.body.message, "Invalid `model` param: Value must be one of (nomic-embed-text, all-minilm)");
  }
  const nonStringModel = await noProviderCall(runtime, { model: 7, texts: ["hello"] });
  assert.equal(nonStringModel.body.type, "general_argument_invalid");
  passed("unknown_model");

  const oversized = await noProviderCall(runtime, { texts: Array.from({ length: 106 }, (_, index) => "text " + index) });
  assert.equal(
    oversized.body.message,
    "Invalid `texts` param: Value must a valid array no longer than 105 items and Value must be a valid string and at least 1 chars and not be blank",
  );
  passed("oversized_batch");

  // The provider's token limit is reported with the index inside the whole
  // request, not the provider batch.
  const tooLongBefore = providerCalls.length;
  const tooLong = await request(runtime, { body: { texts: ["hello world", "please text-too-long"] } });
  assert.equal(tooLong.status, 400, tooLong.text);
  assert.equal(tooLong.body.type, "general_embedding_text_too_long");
  assert.equal(
    tooLong.body.message,
    "Text at index 1 has 9000 tokens, but nomic-embed-text accepts up to 8192. Split it into smaller chunks and try again.",
  );
  assert.equal(providerCalls.length, tooLongBefore + 1, "text_too_long is not retried");
  passed("text_too_long_index");

  // 105 texts are two provider chunks. The second chunk fails as a whole, so
  // its five texts carry an error entry while the first hundred succeed.
  const partial = Array.from({ length: 105 }, (_, index) => (index === 100 ? "provider-failure" : "text " + index));
  const partialBefore = providerCalls.length;
  const partialResponse = await request(runtime, { body: { texts: partial } });
  assert.equal(partialResponse.status, 200, partialResponse.text);
  assert.equal(partialResponse.body.total, 105);
  for (const result of partialResponse.body.embeddings.slice(0, 100)) {
    assert.equal(result.error, "");
    assert.equal(result.embedding.length, 768);
  }
  for (const result of partialResponse.body.embeddings.slice(100)) {
    assert.equal(result.error, "Error while generating embedding");
    assert.deepEqual(result.embedding, []);
    assert.equal(result.dimension, 768);
  }
  assert.ok(providerCalls.length > partialBefore + 1, "the failed chunk is retried");
  passed("partial_batch_failure");

  const allFailed = await request(runtime, { body: { texts: ["provider-failure", "provider-failure"] } });
  assert.equal(allFailed.status, 503, allFailed.text);
  assert.equal(allFailed.body.type, "general_embedding_unavailable");
  assert.equal(
    allFailed.body.message,
    "The embedding service could not generate embeddings for this request. Please try again later.",
  );
  assert.equal(allFailed.text.includes("provider-failure"), false, "provider errors are not echoed");
  passed("all_texts_fail_503");

  const unreachable = await request(runtime, { body: { texts: ["provider-unreachable"] } });
  assert.equal(unreachable.status, 503, unreachable.text);
  assert.equal(unreachable.body.type, "general_embedding_unavailable");
  passed("provider_unreachable_503");

  // Authorisation: guests, a key without the scope, another project's key and
  // an unsupported credential. The matching key on the other project works,
  // which keeps the two projects isolated on the same Worker.
  const guest = await request(runtime, { credential: null, body: { texts: ["hello"] } });
  assert.equal(guest.status, 401, guest.text);
  assert.equal(guest.body.type, "general_unauthorized_scope");
  assert.equal(guest.body.message, 'User (role: guests) missing scopes (["embeddings.write"])');
  passed("guest_unauthorized");

  const readOnly = await request(runtime, { credential: readKey, body: { texts: ["hello"] } });
  assert.equal(readOnly.status, 401, readOnly.text);
  assert.equal(readOnly.body.type, "general_unauthorized_scope");
  assert.equal(readOnly.body.message, 'User (role: applications) missing scopes (["embeddings.write"])');
  passed("key_without_scope");

  const foreignKey = await request(runtime, { credential: otherKey, body: { texts: ["hello"] } });
  assert.equal(foreignKey.status, 401, foreignKey.text);
  assert.equal(foreignKey.body.type, "user_unauthorized");
  const crossProject = await request(runtime, { projectId: otherProject, credential: key, body: { texts: ["hello"] } });
  assert.equal(crossProject.status, 401, crossProject.text);
  assert.equal(crossProject.body.type, "user_unauthorized");
  passed("project_isolation");

  const otherSuccess = await request(runtime, {
    projectId: otherProject,
    credential: otherKey,
    body: { texts: ["other project"] },
  });
  assert.equal(otherSuccess.status, 200, otherSuccess.text);
  assert.equal(otherSuccess.body.total, 1);
  passed("other_project_key");

  const bearer = await request(runtime, {
    credential: null,
    headers: { authorization: "Bearer some-token" },
    body: { texts: ["hello"] },
  });
  assert.equal(bearer.status, 501, bearer.text);
  assert.equal(bearer.body.type, "user_auth_method_unsupported");
  passed("unsupported_credentials_501");

  const admin = await request(runtime, {
    credential: null,
    path: "/v1/embeddings/text?mode=admin",
    body: { texts: ["hello"] },
  });
  assert.equal(admin.status, 401, admin.text);
  assert.equal(admin.body.type, "user_unauthorized");
  passed("admin_mode_without_session");

  const wrongMethod = await request(runtime, { method: "GET" });
  assert.equal(wrongMethod.status, 404, wrongMethod.text);
  assert.equal(wrongMethod.body.type, "general_route_not_found");
  passed("wrong_method_404");

  await runtime.dispose();
  runtime = null;

  // The deployment switch turns the service off before the provider is
  // reached.
  const disabledCalls = [];
  const disabled = await boot(
    { _APP_EMBEDDING: "disabled" },
    async (request) => {
      disabledCalls.push(request.url);
      return json({ embeddings: [] }, 200);
    },
  );
  runtime = disabled.runtime;
  const disabledResponse = await request(runtime, { body: { texts: ["hello"] } });
  assert.equal(disabledResponse.status, 403, disabledResponse.text);
  assert.equal(disabledResponse.body.type, "general_service_disabled");
  assert.equal(
    disabledResponse.body.message,
    "The requested service is disabled. You can enable the service from the Appwrite console.",
  );
  assert.equal(disabledCalls.length, 0, "a disabled service must not reach the provider");
  passed("provider_disabled_403");
  await runtime.dispose();
  runtime = null;

  // Without `_APP_EMBEDDING_ENDPOINT` the reference still calls its default
  // container address; an unreachable provider is the reference's 503, never
  // fabricated vectors.
  const defaultEndpointCalls = [];
  const missingEndpoint = await boot(
    { _APP_EMBEDDING_ENDPOINT: "" },
    async (request) => {
      defaultEndpointCalls.push(request.url);
      return new Response("unavailable", { status: 503 });
    },
  );
  runtime = missingEndpoint.runtime;
  const missingResponse = await request(runtime, { body: { texts: ["hello"] } });
  assert.equal(missingResponse.status, 503, missingResponse.text);
  assert.equal(missingResponse.body.type, "general_embedding_unavailable");
  assert.deepEqual(missingResponse.body.embeddings, undefined);
  assert.ok(defaultEndpointCalls.length > 0);
  assert.equal(defaultEndpointCalls[0], "http://appwrite-embedding:3000/embed");
  passed("missing_endpoint_503");

  process.stdout.write(
    JSON.stringify({ suite: "embeddings-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  if (runtime) {
    await runtime.dispose();
  }
}