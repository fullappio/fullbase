// GraphQL adapter proof.
//
// Exercises the executable schema and transport on a fresh local state:
// introspection, variables/fragments/aliases/directives, a resolver error that
// keeps partial data and a path, a 204 delete passthrough, a file download
// passthrough, batching limits, an unauthorized field, project isolation and
// every advertised field whose REST handler is not ported yet.
//
// Run after building the Worker and applying the migrations in a fresh local
// state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-graphql-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-graphql-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/graphql-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-graphql-state/v3
//
// Two projects are seeded: `graphql-proof` with a read key and a broad key,
// and `graphql-proof-other`, used for isolation checks. The proof runs with
// raised GraphQL depth/complexity limits so the argument introspection query
// fits; the candidate still enforces the configured limits.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node graphql-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "graphql-proof";
const other = "graphql-proof-other";
const readKey = "standard_synthetic_graphql_read";
const broadKey = "standard_synthetic_graphql_broad";
const stamp = "2026-01-01T00:00:00.000+00:00";
const bucket = "graphql-proof-bucket";
const generation = "graphql-proof-generation";
const file = "graphql-proof-file";
const fileObject = "graphql-proof/file";
const team = "graphql-proof-team";
const fileBytes = "proof";

// A field whose REST route is not ported must refuse with the reference
// `general_feature_unsupported` message, never a fabricated payload and never
// the router fallback detail.
const UNSUPPORTED = "This feature is not supported with your current configuration.";
const ROUTE_NOT_FOUND =
  "Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.";

// Fields backed by a route the Console audit (`docs/console-api-coverage.md`)
// reports missing, using the field names this schema generates. The sweep
// below fails when an unexpected field reports the unsupported error, so a
// handler that lands does not need a list update; a handler that disappears
// does.
const KNOWN_MISSING = new Set([
  "monitorsDelete",
  "monitorsCreateUsageMonitor",
  "monitorsUpdateUsageMonitor",
  "sitesListTemplates",
  "sitesGetTemplate",
  "sitesCreateTemplateDeployment",
  "sitesCreateVcsDeployment",
  "functionsListTemplates",
  "functionsGetTemplate",
  "functionsCreateTemplateDeployment",
  "functionsCreateVcsDeployment",
  "projectUpdateSMTP",
  "projectCreateSMTPTest",
  "projectUpdateLDAP",
  "projectCreateLDAPTest",
  "projectListVideoProfiles",
  "projectGetVideoProfile",
  "projectCreateVideoProfile",
  "projectUpdateVideoProfile",
  "projectDeleteVideoProfile",
  "usersUpdateMFA",
  "usersUpdateMfa",
  "usersDeleteMFAAuthenticator",
  "usersDeleteMfaAuthenticator",
  "vcsUpdateExternalDeployments",
  "pingGet",
]);

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "graphql-proof:" + scenario, status: "passed" });

const runtime = new Miniflare(convertV4MiniflareOptions({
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
  queueProducers: { EVENTS: "graphql-proof-events" },
  queueConsumers: { "graphql-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
  outboundService() {
    return new Response("Outbound traffic disabled", { status: 503 });
  },
  bindings: {
    APP_LOCALE: "en",
    _APP_GRAPHQL_MAX_DEPTH: "20",
    _APP_GRAPHQL_MAX_COMPLEXITY: "100000",
    // The audit sweep makes hundreds of calls from one address.
    _APP_OPTIONS_ABUSE_INCREASED_LIMIT_PROJECTS: project,
  },
}));

function digest(key) {
  return createHash("sha256").update(key).digest("hex");
}

async function seed(db) {
  await db.batch([
    db.prepare("INSERT OR REPLACE INTO platform_projects(id, graphql_enabled) VALUES(?, 1),(?, 1)").bind(project, other),
    db
      .prepare("INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?),(?,?,?)")
      .bind(
        project, digest(readKey), JSON.stringify(["locale.read", "tables.read", "rows.read", "buckets.read", "files.read", "teams.write"]),
        other, digest(readKey), "[]",
      ),
    db
      .prepare("INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(broadKey), JSON.stringify(["locale.read", "tables.read", "rows.read", "buckets.read", "files.read", "teams.write"])),
    db
      .prepare("INSERT OR REPLACE INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,?,?,?)")
      .bind(project, bucket, generation, JSON.stringify({
        $id: bucket,
        name: "GraphQL proof",
        enabled: true,
        fileSecurity: false,
        transformations: true,
        compression: "none",
        maximumFileSize: 100_000_000,
        allowedFileExtensions: [],
        $permissions: ['read("any")'],
      })),
    db
      .prepare(
        "INSERT OR REPLACE INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state,reserved_until_ms,response) " +
          "VALUES(?,?,?,?,?,'ready',0,?)",
      )
      .bind(project, bucket, generation, file, fileObject, JSON.stringify({
        $id: file,
        name: "proof.txt",
        mimeType: "text/plain",
        sizeOriginal: fileBytes.length,
        compression: "none",
        $permissions: ['read("any")'],
      })),
    db
      .prepare("INSERT OR REPLACE INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES(?,?,?,?,?,?)")
      .bind(project, team, "GraphQL proof", "{}", stamp, stamp),
  ]);
  await (await runtime.getR2Bucket("FILES")).put(fileObject, fileBytes);
}

async function graphql(query, { variables, operationName, key = broadKey, target = project, method = "POST", path = "/v1/graphql", sdk = false, envelope = false } = {}) {
  const headers = { "x-appwrite-project": target };
  if (key) {
    headers["x-appwrite-key"] = key;
  }
  if (sdk) {
    headers["x-sdk-graphql"] = "true";
  }
  let body;
  let requestPath = path;
  if (method === "GET") {
    const params = new URLSearchParams({ query });
    if (operationName) params.set("operationName", operationName);
    if (variables) params.set("variables", JSON.stringify(variables));
    requestPath += "?" + params;
  } else {
    headers["content-type"] = "application/json";
    if (Array.isArray(query) || envelope) {
      body = JSON.stringify(query);
    } else {
      body = JSON.stringify({ query, variables, operationName });
    }
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + requestPath, { method, headers, body });
  const contentType = response.headers.get("content-type") ?? "";
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    // Binary passthrough and redirects are not JSON.
  }
  return { status: response.status, headers: response.headers, text, json, contentType };
}

function typeString(type) {
  if (type.kind === "NON_NULL") return typeString(type.ofType) + "!";
  if (type.kind === "LIST") return "[" + typeString(type.ofType) + "]";
  return type.name;
}

function unwrap(type) {
  let current = type;
  while (current.kind === "NON_NULL" || current.kind === "LIST") current = current.ofType;
  return current;
}

function argumentValue(type) {
  let current = type;
  while (current.kind === "NON_NULL") current = current.ofType;
  if (current.kind === "LIST") return [];
  switch (current.name) {
    case "Int":
      return 1;
    case "Float":
      return 1.5;
    case "Boolean":
      return false;
    case "Json":
    case "Assoc":
      return {};
    case "InputFile":
      return undefined;
    default:
      return "x";
  }
}

const ARGUMENT_INTROSPECTION = `{
  query: __type(name: "Query") { fields { name args { name type { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
  mutation: __type(name: "Mutation") { fields { name args { name type { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}`;

function auditOperation(field) {
  const variables = {};
  const definitions = [];
  const args = [];
  let index = 0;
  for (const arg of field.args) {
    if (arg.type.kind !== "NON_NULL") continue;
    const value = argumentValue(arg.type);
    if (value === undefined) return null;
    const name = "v" + index++;
    variables[name] = value;
    definitions.push("$" + name + ": " + typeString(arg.type));
    args.push(arg.name + ": $" + name);
  }
  const query =
    (field.onMutation ? "mutation" : "query") +
    " Audit" + (definitions.length ? "(" + definitions.join(", ") + ")" : "") +
    " { field: " + field.name + (args.length ? "(" + args.join(", ") + ")" : "") + " { __typename } }";
  return { query, variables };
}

async function audit(field, key) {
  const operation = auditOperation(field);
  if (!operation) return { skipped: true };
  const result = await graphql(operation.query, { variables: operation.variables, key });
  if (result.status !== 200 || !result.contentType.startsWith("application/json")) {
    // A redirect or binary passthrough is handler-backed.
    return { passthrough: true };
  }
  const errors = result.json?.errors ?? [];
  return {
    json: result.json,
    messages: errors.map((error) => error.message),
    unsupported: errors.some((error) => error.message === UNSUPPORTED),
    raw: errors.some((error) => error.message === ROUTE_NOT_FOUND),
    data: result.json?.data,
  };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await seed(db);

  // Introspection: the schema is executable, carries the reference scalar and
  // union shapes, and includes inherited model fields.
  const introspection = await graphql(`{
    __schema { queryType { name } mutationType { name } }
    json: __type(name: "Json") { kind name }
    assoc: __type(name: "Assoc") { kind name }
    input: __type(name: "InputFile") { kind name }
    attribute: __type(name: "AttributeString") { fields { name } }
    row: __type(name: "Row") { fields { name } }
    policies: __type(name: "Policies") { kind possibleTypes { name } }
    oauth: __type(name: "Query") { fields { name args { name } } }
  }`);
  assert.equal(introspection.status, 200);
  assert.equal(introspection.json.data.__schema.queryType.name, "Query");
  assert.equal(introspection.json.data.__schema.mutationType.name, "Mutation");
  for (const scalar of ["json", "assoc", "input"]) {
    assert.equal(introspection.json.data[scalar].kind, "SCALAR");
  }
  const attributeFields = introspection.json.data.attribute.fields.map((field) => field.name);
  for (const field of ["key", "type", "status", "required", "size", "_createdAt"]) {
    assert.ok(attributeFields.includes(field), "AttributeString inherits " + field);
  }
  const rowFields = introspection.json.data.row.fields.map((field) => field.name);
  for (const field of ["_id", "data"]) {
    assert.ok(rowFields.includes(field), "Row exposes " + field);
  }
  assert.equal(introspection.json.data.policies.kind, "UNION");
  assert.ok(introspection.json.data.policies.possibleTypes.length >= 20);
  const queryFields = new Map(introspection.json.data.oauth.fields.map((field) => [field.name, field]));
  assert.ok(queryFields.has("projectGetOAuth2Provider"));
  assert.deepEqual(queryFields.get("projectGetOAuth2Provider").args.map((arg) => arg.name), ["providerId"]);
  passed("introspection");

  // Argument shapes: required file input, JSON service account, associative
  // preferences and list coercion all match the reference mapper.
  const shape = await graphql(`{
    storage: __type(name: "Mutation") { fields { name args { name type { kind name ofType { kind name } } } } }
  }`);
  const storageFile = shape.json.data.storage.fields.find((field) => field.name === "storageCreateFile");
  assert.equal(storageFile.args.find((arg) => arg.name === "file").type.kind, "NON_NULL");
  assert.equal(storageFile.args.find((arg) => arg.name === "file").type.ofType.name, "InputFile");
  passed("argument_shapes");

  // Variables, named fragments, aliases and @skip/@include.
  const variables = await graphql(
    `query First { localeListCodes(total: true) { total } }
     query Chosen($total: Boolean!, $skip: Boolean!, $show: Boolean!) {
       chosen: localeListCodes(total: $total) { ...Counts ignored: total @skip(if: $skip) }
       included: localeListCodes(total: false) { ... on LocaleCodeList { total } alias: total @include(if: $show) }
     }
     fragment Counts on LocaleCodeList { total }`,
    { operationName: "Chosen", variables: { total: false, skip: true, show: false } },
  );
  assert.equal(variables.status, 200);
  assert.equal(variables.json.data.First, undefined);
  assert.equal(variables.json.data.chosen.total, 0);
  assert.equal(variables.json.data.chosen.ignored, undefined);
  assert.equal(variables.json.data.included.total, 0);
  assert.equal(variables.json.data.included.alias, undefined);
  assert.equal(variables.json.errors, undefined);
  passed("variables_fragments_aliases_directives");

  // GET transport, including an empty operationName being ignored.
  const get = await graphql(
    "query Get($total: Boolean!) { localeListCodes(total: $total) { total } }",
    { method: "GET", variables: { total: false }, operationName: "" },
  );
  assert.equal(get.status, 200);
  assert.equal(get.json.data.localeListCodes.total, 0);
  const getMutation = await graphql("mutation { accountCreateAnonymousSession { current } }", { method: "GET" });
  assert.equal(getMutation.status, 405);
  assert.equal(getMutation.json.type, "graphql_method_unsupported");
  assert.equal(getMutation.headers.get("allow"), "POST");
  passed("get_transport");

  // A resolver error keeps the successful sibling and reports the field path.
  const partial = await graphql(
    `query Partial($databaseId: String!, $tableId: String!, $rowId: String!) {
       found: localeGet { ip }
       missing: tablesDBGetRow(databaseId: $databaseId, tableId: $tableId, rowId: $rowId) { _id }
     }`,
    { variables: { databaseId: "graphql-proof-missing-db", tableId: "missing", rowId: "missing" } },
  );
  assert.equal(partial.status, 200);
  assert.equal(typeof partial.json.data.found.ip, "string");
  assert.equal(partial.json.data.missing, null);
  assert.equal(partial.json.errors.length, 1);
  assert.deepEqual(partial.json.errors[0].path, ["missing"]);
  assert.match(partial.json.errors[0].message, /Database with the requested ID 'graphql-proof-missing-db' could not be found\./);
  passed("partial_data_error_path");

  // A delete is a 204 passthrough, not a GraphQL envelope with a status field.
  const deleted = await graphql(`mutation DeleteTeam($teamId: String!) { teamsDelete(teamId: $teamId) { status } }`, {
    variables: { teamId: team },
  });
  assert.equal(deleted.status, 204);
  assert.equal(deleted.text, "");
  passed("no_content_passthrough");

  // A download is the raw file body and its own headers.
  const download = await graphql(
    `query Download($bucketId: String!, $fileId: String!) {
       storageGetFileDownload(bucketId: $bucketId, fileId: $fileId) { status }
     }`,
    { variables: { bucketId: bucket, fileId: file } },
  );
  assert.equal(download.status, 200);
  assert.equal(download.text, fileBytes);
  assert.match(download.contentType, /^text\/plain/);
  assert.match(download.headers.get("content-disposition") ?? "", /^attachment;/);
  passed("file_download_passthrough");

  // Batching: an array returns an array; one item returns one object; the
  // configured maximum rejects the rest before execution.
  const ten = Array.from({ length: 10 }, () => ({ query: "{ __typename }" }));
  const batched = await graphql(ten);
  assert.equal(batched.status, 200);
  assert.ok(Array.isArray(batched.json));
  assert.equal(batched.json.length, 10);
  assert.equal(batched.json[0].data.__typename, "Query");
  const eleven = Array.from({ length: 11 }, () => ({ query: "{ __typename }" }));
  const tooMany = await graphql(eleven);
  assert.equal(tooMany.status, 400);
  assert.equal(tooMany.json.type, "graphql_too_many_queries");
  assert.equal(tooMany.json.message, "Too many queries.");
  const single = await graphql([{ query: "{ __typename }" }]);
  assert.equal(single.status, 200);
  assert.equal(Array.isArray(single.json), false);
  assert.equal(single.json.data.__typename, "Query");
  const empty = await graphql([]);
  assert.equal(empty.status, 400);
  assert.equal(empty.json.type, "graphql_no_query");
  const sdk = await graphql({ query: [{ query: "{ __typename }" }] }, { envelope: true, sdk: true });
  assert.equal(sdk.status, 200);
  passed("batch_limits");

  // An authenticated caller without the route scope gets a field error, not a
  // downgraded or partially executed field.
  const unauthorized = await graphql("{ usersList { total } }");
  assert.equal(unauthorized.status, 200);
  assert.deepEqual(unauthorized.json.errors[0].path, ["usersList"]);
  assert.match(unauthorized.json.errors[0].message, /missing scopes \(\["users\.read"\]\)/);
  assert.equal(unauthorized.json.data.usersList, null);
  passed("unauthorized_field");

  // Project isolation: the same bucket and file ids resolve in the project
  // that owns them and never in another tenant.
  const isolation = await graphql(
    `query CrossTenant($bucketId: String!, $fileId: String!) {
       storageGetFileDownload(bucketId: $bucketId, fileId: $fileId) { status }
     }`,
    { variables: { bucketId: bucket, fileId: file }, target: other, key: null },
  );
  assert.equal(isolation.status, 200);
  assert.match(isolation.json.errors[0].message, /Storage bucket with the requested ID could not be found\./);
  assert.equal(isolation.json.data.storageGetFileDownload, null);
  assert.equal(isolation.text.includes(fileBytes), false);
  passed("project_isolation");

  // Missing handlers: every audited field refuses with the reference
  // unsupported message (or is absent), never a fabricated payload.
  const auditKey = readKey;
  const introspectionArguments = (await graphql(ARGUMENT_INTROSPECTION)).json.data;
  const allFields = [
    ...introspectionArguments.query.fields.map((field) => ({ ...field, onMutation: false })),
    ...introspectionArguments.mutation.fields
      .filter((field) => !field.name.startsWith("account"))
      .map((field) => ({ ...field, onMutation: true })),
  ];
  const missing = new Set();
  for (const field of allFields) {
    const result = await audit(field, auditKey);
    if (result.raw) {
      assert.fail(field.name + " leaked the router route-not-found detail: " + result.messages.join(" | "));
    }
    if (result.unsupported) {
      missing.add(field.name);
      assert.ok(
        KNOWN_MISSING.has(field.name),
        field.name + " resolves to a missing REST handler but is not in the audit list",
      );
      assert.equal(result.data?.field, null, field.name + " returns no fabricated payload");
    }
  }
  passed("missing_handler_refusals");

  process.stdout.write(
    JSON.stringify({
      suite: "graphql-proof",
      scope: "candidate",
      status: "passed",
      known_missing_working: [...KNOWN_MISSING].filter((name) => !missing.has(name)),
      missing: [...missing],
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}