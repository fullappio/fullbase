// GraphQL schema proof.
//
// Boots the built Worker in Miniflare on a fresh D1/R2 state and proves the
// executable schema against the reference surface described by
// `src/Appwrite/GraphQL/Schema.php` and `src/Appwrite/GraphQL/Types/Mapper.php`:
//
//   - introspection exposes Query/Mutation, the Json/Assoc/InputFile scalars,
//     inherited response-model fields, and the reference argument names;
//   - every service that exists in the Worker is reachable through a field
//     (account, users, teams, databases/TablesDB, storage, Functions, Sites,
//     Messaging, Project, ping, locale);
//   - variables, default values, named and inline fragments, aliases,
//     @skip/@include and `__typename` resolve like graphql-php;
//   - a resolver failure keeps the successful sibling and reports the field
//     path; validation, syntax, variable and scope errors keep the reference
//     response shape (HTTP 200, `errors`, no `data` when nothing ran);
//   - handler-written responses (204 delete, file download, `Pong!`) are not
//     wrapped in a JSON envelope;
//   - batching, the batch limit, the SDK envelope and both content types work;
//   - project isolation, field scopes and `mode=admin` are enforced;
//   - a sweep of every advertised Query and Mutation field reports no
//     `general_feature_unsupported` refusal.
//
// Build the Worker and apply the migrations to a fresh local state first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   rm -rf /tmp/fullboard-graphql-schema-state
//   node crates/fullboard/worker/proofs/graphql-schema-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-graphql-schema-state/v3
//
// The proof seeds three projects: `graphql-schema-a` (the functional suite),
// `graphql-schema-b` (isolation) and `graphql-schema-sweep` (the field sweep,
// which includes destructive mutations). A console owner membership is seeded
// for the admin-mode checks.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sessionCredential, sha256 } from "../../migration/fixtures/worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node graphql-schema-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../migrations");

const project = "graphql-schema-a";
const other = "graphql-schema-b";
const sweep = "graphql-schema-sweep";
const consoleProject = "console";
const broadKey = "standard_synthetic_graphql_schema_broad";
const readKey = "standard_synthetic_graphql_schema_read";
const otherKey = "standard_synthetic_graphql_schema_other";
const sweepKey = "standard_synthetic_graphql_schema_sweep";
const consoleUser = "graphql-schema-console-admin";
const consoleSecret = "synthetic-graphql-schema-console-session";
const team = "graphql-schema-team";
const consoleTeam = "graphql-schema-console-team";
const stamp = "2026-01-01T00:00:00.000+00:00";
const bucket = "graphql-schema-bucket";
const fileId = "graphql-schema-file";
const fileBody = "graphql schema proof";
const databaseId = "graphql-schema-db";
const tableId = "graphql-schema-table";
const rowId = "graphql-schema-row";
const functionId = "graphql-schema-function";
const siteId = "graphql-schema-site";
const topicId = "graphql-schema-topic";
const accountEmail = "graphql-schema-user@example.test";
const accountPassword = "graphql-schema-password";
const UNSUPPORTED = "This feature is not supported with your current configuration.";

const PROJECT_SCOPES = [
  "project.read", "project.write", "usage.read", "keys.read", "keys.write", "platforms.read",
  "platforms.write", "mocks.read", "mocks.write", "policies.read", "policies.write",
  "project.policies.read", "project.policies.write", "project.videos.profiles.read",
  "project.videos.profiles.write", "project.oauth2.read", "project.oauth2.write",
  "project.ldap.write", "templates.read", "templates.write", "stages.read", "stages.write",
  "users.read", "users.write", "sessions.read", "sessions.write", "teams.read", "teams.write",
  "databases.read", "databases.write", "tables.read", "tables.write", "columns.read",
  "columns.write", "indexes.read", "indexes.write", "rows.read", "rows.write",
  "embeddings.write", "collections.read", "collections.write", "attributes.read",
  "attributes.write", "documents.read", "documents.write", "documentsdb.read",
  "documentsdb.write", "documentsdb.collections.read", "documentsdb.collections.write",
  "documentsdb.documents.read", "documentsdb.documents.write", "documentsdb.indexes.read",
  "documentsdb.indexes.write", "vectorsdb.read", "vectorsdb.write",
  "vectorsdb.collections.read", "vectorsdb.collections.write", "vectorsdb.documents.read",
  "vectorsdb.documents.write", "vectorsdb.indexes.read", "vectorsdb.indexes.write",
  "buckets.read", "buckets.write", "files.read", "files.write", "tokens.read", "tokens.write",
  "functions.read", "functions.write", "executions.read", "executions.write", "execution.read",
  "execution.write", "sites.read", "sites.write", "log.read", "log.write", "providers.read",
  "providers.write", "topics.read", "topics.write", "subscribers.read", "subscribers.write",
  "targets.read", "targets.write", "messages.read", "messages.write", "rules.read", "rules.write",
  "webhooks.read", "webhooks.write", "monitors.read", "monitors.write", "alerts.read",
  "alerts.write", "locale.read", "avatars.read", "avatars.write", "health.read",
  "assistant.read", "migrations.read", "migrations.write", "schedules.read", "schedules.write",
  "vcs.read", "vcs.write", "insights.read", "insights.write", "reports.read", "reports.write",
  "reviews.read", "reviews.write", "presences.read", "presences.write", "videos.play",
  "videos.read", "videos.write",
];

const READ_SCOPES = [
  "users.read", "teams.read", "tables.read", "rows.read", "buckets.read", "files.read",
  "functions.read", "sites.read", "providers.read", "topics.read", "messages.read",
  "project.read", "locale.read",
];

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "graphql-schema-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "graphql-schema-events" },
    queueConsumers: { "graphql-schema-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    outboundService() {
      return new Response("Outbound traffic disabled", { status: 503 });
    },
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-graphql-schema-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE_INCREASED_LIMIT_PROJECTS: [project, other, sweep].join(","),
      _APP_GRAPHQL_MAX_DEPTH: "20",
      _APP_GRAPHQL_MAX_COMPLEXITY: "100000",
    },
  }),
);

const digest = (value) => createHash("sha256").update(value).digest("hex");
const profile = (id) => ({
  $id: id,
  $createdAt: stamp,
  $updatedAt: stamp,
  name: id,
  email: `${id}@example.test`,
  emailVerification: true,
  phone: "",
  phoneVerification: false,
  labels: [],
  status: true,
  mfa: false,
  prefs: {},
});

function sessionCookie(response, projectId) {
  const values = response.headers.getSetCookie?.() ?? [response.headers.get("set-cookie") ?? ""];
  for (const value of values) {
    for (const cookie of value.split(/,(?=[^;]+?=)/)) {
      const [pair] = cookie.split(";");
      if (pair.startsWith(`a_session_${projectId}=`)) return pair;
    }
  }
  return "";
}

async function graphql(query, options = {}) {
  const {
    variables,
    operationName,
    key = broadKey,
    target = project,
    method = "POST",
    path = "/v1/graphql",
    sdk = false,
    contentType = "application/json",
    body,
    headers: extraHeaders = {},
    cookie,
    mode,
    session,
    raw,
  } = options;
  const headers = { "x-appwrite-project": target, ...extraHeaders };
  if (key) headers["x-appwrite-key"] = key;
  if (cookie) headers.cookie = cookie;
  if (session) headers["x-appwrite-session"] = session;
  if (mode) headers["x-appwrite-mode"] = mode;
  if (sdk) headers["x-sdk-graphql"] = "true";
  let requestPath = path;
  let payload = body;
  if (method === "GET") {
    const params = new URLSearchParams();
    params.set("query", query);
    if (operationName) params.set("operationName", operationName);
    if (variables !== undefined) params.set("variables", JSON.stringify(variables));
    requestPath += "?" + params;
  } else if (raw !== undefined) {
    headers["content-type"] = contentType;
    payload = raw;
  } else if (contentType !== "application/graphql" && !(payload instanceof FormData)) {
    headers["content-type"] = contentType;
    payload = body ?? JSON.stringify({ query, variables, operationName });
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + requestPath, { method, headers, body: payload });
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    // Handler-written bodies and downloads are not JSON.
  }
  return { status: response.status, headers: response.headers, text, json, contentType: response.headers.get("content-type") ?? "" };
}

function success(result, label, status = 200) {
  assert.equal(result.status, status, `${label}: expected ${status}, got ${result.status}: ${result.text}`);
  assert.equal(result.json?.errors, undefined, `${label}: unexpected errors ${JSON.stringify(result.json?.errors)}`);
  assert.ok(result.json?.data, `${label}: missing data`);
  return result.json.data;
}

function field(result, name, label) {
  const data = success(result, label);
  assert.ok(name in data, `${label}: missing field ${name}`);
  return data[name];
}

function error(result, label) {
  assert.equal(result.status, 200, `${label}: expected 200, got ${result.status}: ${result.text}`);
  assert.ok(Array.isArray(result.json?.errors) && result.json.errors.length > 0, `${label}: missing errors`);
  return result.json.errors;
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const [id, display, metadata] of [
    [project, "GraphQL schema A", { teamId: team, $createdAt: stamp, $updatedAt: stamp }],
    [other, "GraphQL schema B", { teamId: "graphql-schema-other-team", $createdAt: stamp, $updatedAt: stamp }],
    [sweep, "GraphQL schema sweep", { $createdAt: stamp, $updatedAt: stamp }],
  ]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata,display_name) VALUES(?,1,1,1,1,'{}','{}',?,?)",
      id,
      JSON.stringify(metadata),
      display,
    );
  }
  for (const [id, key, scopes] of [
    [project, broadKey, PROJECT_SCOPES],
    [project, readKey, READ_SCOPES],
    [other, otherKey, PROJECT_SCOPES],
    [sweep, sweepKey, PROJECT_SCOPES],
  ]) {
    await exec(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      id,
      digest(key),
      JSON.stringify(scopes),
    );
  }

  // A console owner membership for the `mode=admin` checks.
  await exec(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
    consoleProject,
    consoleUser,
    JSON.stringify(profile(consoleUser)),
    `${consoleProject}.${consoleUser}@example.test`,
  );
  await exec(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    consoleProject,
    consoleUser,
    "graphql-schema-console-session",
    sha256(consoleSecret),
    Date.now() - 60_000,
    Date.now() + 86_400_000,
  );
  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    consoleProject,
    consoleTeam,
    "GraphQL schema console team",
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    consoleProject,
    "graphql-schema-console-membership",
    consoleTeam,
    consoleUser,
    JSON.stringify(["owner"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );

  // ---- introspection ------------------------------------------------------

  const introspection = success(
    await graphql(`{
      __schema { queryType { name } mutationType { name } }
      json: __type(name: "Json") { kind name }
      assoc: __type(name: "Assoc") { kind name }
      input: __type(name: "InputFile") { kind name }
      row: __type(name: "Row") { fields { name } }
      attribute: __type(name: "AttributeString") { fields { name } }
      policies: __type(name: "Policies") { kind possibleTypes { name } }
      query: __type(name: "Query") { fields { name args { name type { kind name ofType { kind name } } } } }
      mutation: __type(name: "Mutation") { fields { name args { name type { kind name ofType { kind name ofType { kind name } } } } } }
    }`),
    "introspection",
  );
  assert.equal(introspection.__schema.queryType.name, "Query");
  assert.equal(introspection.__schema.mutationType.name, "Mutation");
  for (const scalar of ["json", "assoc", "input"]) assert.equal(introspection[scalar].kind, "SCALAR");
  const rowFields = introspection.row.fields.map((entry) => entry.name);
  for (const name of ["_id", "_createdAt", "_updatedAt", "data"]) assert.ok(rowFields.includes(name), `Row.${name}`);
  const attributeFields = introspection.attribute.fields.map((entry) => entry.name);
  for (const name of ["key", "type", "status", "required", "size", "_createdAt"]) {
    assert.ok(attributeFields.includes(name), `AttributeString.${name}`);
  }
  assert.equal(introspection.policies.kind, "UNION");
  assert.ok(introspection.policies.possibleTypes.length >= 20);

  const queries = new Map(introspection.query.fields.map((entry) => [entry.name, entry]));
  const mutations = new Map(introspection.mutation.fields.map((entry) => [entry.name, entry]));
  for (const name of [
    "accountGet", "usersList", "usersGet", "teamsList", "teamsGet", "databasesList",
    "tablesDBListRows", "tablesDBGetRow", "storageListFiles", "storageGetFile",
    "functionsList", "functionsGet", "sitesList", "sitesGet", "messagingListTopics",
    "messagingGetTopic", "projectGet", "projectListKeys", "pingGet", "localeListCodes",
  ]) {
    assert.ok(queries.has(name), `Query.${name}`);
  }
  for (const name of [
    "accountCreate", "usersCreate", "usersUpdate", "teamsCreate", "teamsDelete",
    "tablesDBCreateRow", "tablesDBUpdateRow", "tablesDBDeleteRow", "storageCreateFile",
    "storageDeleteFile", "functionsCreate", "functionsDelete", "sitesCreate", "sitesDelete",
    "messagingCreateTopic", "messagingDeleteTopic", "projectCreateKey", "projectUpdatePrefs",
  ]) {
    assert.ok(mutations.has(name), `Mutation.${name}`);
  }
  const fileArg = mutations.get("storageCreateFile").args.find((entry) => entry.name === "file");
  assert.equal(fileArg.type.kind, "NON_NULL");
  assert.equal(fileArg.type.ofType.name, "InputFile");
  const fcmArg = mutations.get("messagingCreateFCMProvider").args.find((entry) => entry.name === "serviceAccountJSON");
  assert.equal(fcmArg.type.name, "Json", "FCM serviceAccountJSON is the Json scalar");
  assert.deepEqual(
    queries.get("projectGetOAuth2Provider").args.map((entry) => entry.name),
    ["providerId"],
    "provider alias argument name",
  );
  for (const name of ["databaseId", "tableId", "rowId"]) {
    assert.ok(queries.get("tablesDBGetRow").args.some((entry) => entry.name === name), `getRow.${name}`);
  }
  assert.deepEqual(
    queries.get("localeListCodes").args.map((entry) => entry.name),
    ["total"],
    "localeListCodes argument",
  );
  passed("introspection");

  // ---- variables, fragments, aliases, defaults, directives, __typename ----

  const composition = success(
    await graphql(
      `query First($total: Boolean!) { localeListCodes(total: $total) { total } }
       query Chosen($total: Boolean = false, $skip: Boolean = true, $show: Boolean = false) {
         chosen: localeListCodes(total: $total) {
           __typename
           ...Codes
           ignored: total @skip(if: $skip)
         }
         included: localeListCodes(total: false) {
           ... on LocaleCodeList { ...Codes }
           alias: total @include(if: $show)
         }
       }
       fragment Codes on LocaleCodeList { total codes { code } }`,
      { operationName: "Chosen" },
    ),
    "variables_fragments_aliases",
  );
  assert.equal(composition.First, undefined);
  assert.equal(composition.chosen.__typename, "LocaleCodeList");
  assert.equal(typeof composition.chosen.total, "number");
  assert.equal(composition.chosen.ignored, undefined);
  assert.equal(composition.included.__typename, "LocaleCodeList");
  assert.equal(composition.included.alias, undefined);
  passed("variables_defaults_fragments_aliases_directives");

  const typed = success(
    await graphql(
      "query Typed($total: Boolean) { codes: localeListCodes(total: $total) { total } }",
      { variables: { total: false } },
    ),
    "typed_variables",
  );
  assert.equal(typed.codes.total, 0);
  passed("typed_variables");

  // ---- account ------------------------------------------------------------

  const account = field(
    await graphql(
      `mutation Create($userId: String!, $email: String!, $password: String!, $name: String) {
        accountCreate(userId: $userId, email: $email, password: $password, name: $name) {
          _id name email status __typename
        }
      }`,
      { variables: { userId: "graphql-schema-account", email: accountEmail, password: accountPassword, name: "GraphQL Schema" }, key: null },
    ),
    "accountCreate",
    "account_create",
  );
  assert.equal(account._id, "graphql-schema-account");
  assert.equal(account.__typename, "User");
  const session = await graphql(
    `mutation Session($email: String!, $password: String!) {
      accountCreateEmailPasswordSession(email: $email, password: $password) { _id userId current }
    }`,
    { variables: { email: accountEmail, password: accountPassword }, key: null },
  );
  const sessionData = field(session, "accountCreateEmailPasswordSession", "account_session");
  assert.equal(sessionData.userId, "graphql-schema-account");
  const cookie = sessionCookie(session, project);
  assert.match(cookie, new RegExp(`^a_session_${project}=`), "session cookie is forwarded");
  const current = field(
    await graphql(`{ accountGet { _id name email prefs { data } } }`, { key: null, cookie }),
    "accountGet",
    "account_get",
  );
  assert.equal(current._id, "graphql-schema-account");
  const renamed = field(
    await graphql(`mutation { accountUpdateName(name: "GraphQL Renamed") { name } }`, { key: null, cookie }),
    "accountUpdateName",
    "account_update",
  );
  assert.equal(renamed.name, "GraphQL Renamed");
  passed("account_fields");

  // ---- users --------------------------------------------------------------

  const user = field(
    await graphql(
      `mutation Create($userId: String!, $email: String, $password: String, $name: String) {
        usersCreate(userId: $userId, email: $email, password: $password, name: $name) { _id name email status }
      }`,
      { variables: { userId: "graphql-schema-managed", email: "managed@example.test", password: "managed-password", name: "Managed" } },
    ),
    "usersCreate",
    "users_create",
  );
  assert.equal(user._id, "graphql-schema-managed");
  const listedUsers = field(await graphql(`{ usersList(queries: ["limit(10)"], total: true) { total users { _id } } }`), "usersList", "users_list");
  assert.ok(listedUsers.total >= 1);
  assert.ok(listedUsers.users.some((entry) => entry._id === "graphql-schema-managed"));
  const fetchedUser = field(
    await graphql(`query Get($userId: String!) { usersGet(userId: $userId) { _id name } }`, { variables: { userId: "graphql-schema-managed" } }),
    "usersGet",
    "users_get",
  );
  assert.equal(fetchedUser._id, "graphql-schema-managed");
  const updatedUser = field(
    await graphql(
      `mutation Update($userId: String!) { usersUpdateName(userId: $userId, name: "Managed Renamed") { _id name } }`,
      { variables: { userId: "graphql-schema-managed" } },
    ),
    "usersUpdateName",
    "users_update",
  );
  assert.equal(updatedUser.name, "Managed Renamed");
  const managedSession = field(
    await graphql(`mutation Create($userId: String!) { usersCreateSession(userId: $userId) { _id userId } }`, {
      variables: { userId: "graphql-schema-managed" },
    }),
    "usersCreateSession",
    "users_session_create",
  );
  assert.equal(managedSession.userId, "graphql-schema-managed");
  const managedSessions = field(
    await graphql(`query Sessions($userId: String!) { usersListSessions(userId: $userId, total: true) { total sessions { _id } } }`, {
      variables: { userId: "graphql-schema-managed" },
    }),
    "usersListSessions",
    "users_session_list",
  );
  assert.ok(managedSessions.total >= 1);
  passed("users_fields");

  // ---- teams --------------------------------------------------------------

  const createdTeam = field(
    await graphql(
      `mutation Create($teamId: String!, $name: String!) { teamsCreate(teamId: $teamId, name: $name) { _id name total } }`,
      { variables: { teamId: team, name: "GraphQL Schema Team" } },
    ),
    "teamsCreate",
    "teams_create",
  );
  assert.equal(createdTeam._id, team);
  const membership = field(
    await graphql(
      `mutation Member($teamId: String!, $userId: String!, $roles: [String!]!) {
        teamsCreateMembership(teamId: $teamId, userId: $userId, roles: $roles) { _id userId roles teamId }
      }`,
      { variables: { teamId: team, userId: "graphql-schema-managed", roles: ["owner"] } },
    ),
    "teamsCreateMembership",
    "teams_membership_create",
  );
  assert.equal(membership.userId, "graphql-schema-managed");
  const listedTeams = field(await graphql(`{ teamsList(total: true) { total teams { _id } } }`), "teamsList", "teams_list");
  assert.ok(listedTeams.teams.some((entry) => entry._id === team));
  const fetchedTeam = field(
    await graphql(`query Get($teamId: String!) { teamsGet(teamId: $teamId) { _id name total } }`, { variables: { teamId: team } }),
    "teamsGet",
    "teams_get",
  );
  assert.equal(fetchedTeam._id, team);
  const renamedTeam = field(
    await graphql(`mutation Rename($teamId: String!) { teamsUpdateName(teamId: $teamId, name: "Renamed Team") { _id name } }`, {
      variables: { teamId: team },
    }),
    "teamsUpdateName",
    "teams_update",
  );
  assert.equal(renamedTeam.name, "Renamed Team");
  passed("teams_fields");

  // ---- databases and records (TablesDB) -----------------------------------

  const createdDatabase = field(
    await graphql(
      `mutation Create($databaseId: String!, $name: String!) { tablesDBCreate(databaseId: $databaseId, name: $name) { _id name } }`,
      { variables: { databaseId, name: "GraphQL Schema DB" } },
    ),
    "tablesDBCreate",
    "database_create",
  );
  assert.equal(createdDatabase._id, databaseId);
  field(
    await graphql(
      `mutation Table($databaseId: String!, $tableId: String!, $name: String!) {
        tablesDBCreateTable(databaseId: $databaseId, tableId: $tableId, name: $name) { _id name }
      }`,
      { variables: { databaseId, tableId, name: "GraphQL Schema Table" } },
    ),
    "tablesDBCreateTable",
    "table_create",
  );
  const column = field(
    await graphql(
      `mutation Column($databaseId: String!, $tableId: String!) {
        tablesDBCreateStringColumn(databaseId: $databaseId, tableId: $tableId, key: "tag", size: 128, required: false) {
          key type status
        }
      }`,
      { variables: { databaseId, tableId } },
    ),
    "tablesDBCreateStringColumn",
    "column_create",
  );
  assert.equal(column.key, "tag");
  assert.equal(column.type, "string");
  const row = field(
    await graphql(
      `mutation Row($databaseId: String!, $tableId: String!, $rowId: String!) {
        tablesDBCreateRow(databaseId: $databaseId, tableId: $tableId, rowId: $rowId, data: {tag: "first"}) {
          _id data
        }
      }`,
      { variables: { databaseId, tableId, rowId } },
    ),
    "tablesDBCreateRow",
    "row_create",
  );
  assert.equal(row._id, rowId);
  assert.equal(row.data.tag, "first");
  const listedRows = field(
    await graphql(
      `query Rows($databaseId: String!, $tableId: String!) {
        tablesDBListRows(databaseId: $databaseId, tableId: $tableId, queries: ["limit(5)"], total: true) {
          total rows { _id data }
        }
      }`,
      { variables: { databaseId, tableId } },
    ),
    "tablesDBListRows",
    "row_list",
  );
  assert.ok(listedRows.total >= 1);
  assert.ok(listedRows.rows.some((entry) => entry._id === rowId && entry.data.tag === "first"));
  const fetchedRow = field(
    await graphql(
      `query Row($databaseId: String!, $tableId: String!, $rowId: String!) {
        tablesDBGetRow(databaseId: $databaseId, tableId: $tableId, rowId: $rowId) { _id data }
      }`,
      { variables: { databaseId, tableId, rowId } },
    ),
    "tablesDBGetRow",
    "row_get",
  );
  assert.equal(fetchedRow._id, rowId);
  const updatedRow = field(
    await graphql(
      `mutation Update($databaseId: String!, $tableId: String!, $rowId: String!) {
        tablesDBUpdateRow(databaseId: $databaseId, tableId: $tableId, rowId: $rowId, data: {tag: "second"}) {
          _id data
        }
      }`,
      { variables: { databaseId, tableId, rowId } },
    ),
    "tablesDBUpdateRow",
    "row_update",
  );
  assert.equal(updatedRow.data.tag, "second");
  passed("database_fields");

  // ---- legacy databases/documents aliases --------------------------------

  const legacyDatabase = field(
    await graphql(
      `mutation Create($databaseId: String!, $name: String!) { databasesCreate(databaseId: $databaseId, name: $name) { _id name } }`,
      { variables: { databaseId: "graphql-schema-legacy", name: "GraphQL Schema Legacy" } },
    ),
    "databasesCreate",
    "legacy_database_create",
  );
  assert.equal(legacyDatabase._id, "graphql-schema-legacy");
  const legacyCollection = field(
    await graphql(
      `mutation Collection($databaseId: String!, $collectionId: String!, $name: String!) {
        databasesCreateCollection(databaseId: $databaseId, collectionId: $collectionId, name: $name) { _id name }
      }`,
      { variables: { databaseId: "graphql-schema-legacy", collectionId: "graphql-schema-collection", name: "Legacy Collection" } },
    ),
    "databasesCreateCollection",
    "legacy_collection_create",
  );
  assert.equal(legacyCollection._id, "graphql-schema-collection");
  const legacyDocument = field(
    await graphql(
      `mutation Document($databaseId: String!, $collectionId: String!, $documentId: String!) {
        databasesCreateDocument(databaseId: $databaseId, collectionId: $collectionId, documentId: $documentId, data: {}) {
          _id
        }
      }`,
      {
        variables: {
          databaseId: "graphql-schema-legacy",
          collectionId: "graphql-schema-collection",
          documentId: "graphql-schema-document",
        },
      },
    ),
    "databasesCreateDocument",
    "legacy_document_create",
  );
  assert.equal(legacyDocument._id, "graphql-schema-document");
  const legacyDocuments = field(
    await graphql(
      `query Documents($databaseId: String!, $collectionId: String!) {
        databasesListDocuments(databaseId: $databaseId, collectionId: $collectionId, total: true) { total documents { _id } }
      }`,
      { variables: { databaseId: "graphql-schema-legacy", collectionId: "graphql-schema-collection" } },
    ),
    "databasesListDocuments",
    "legacy_document_list",
  );
  assert.ok(legacyDocuments.documents.some((entry) => entry._id === "graphql-schema-document"));
  const legacyDatabases = field(await graphql(`{ databasesList(total: true) { total databases { _id } } }`), "databasesList", "legacy_database_list");
  assert.ok(legacyDatabases.databases.some((entry) => entry._id === "graphql-schema-legacy"));
  passed("legacy_database_fields");

  // ---- storage ------------------------------------------------------------

  const createdBucket = field(
    await graphql(
      `mutation Bucket($bucketId: String!, $name: String!) {
        storageCreateBucket(bucketId: $bucketId, name: $name, permissions: ["read(\\"any\\")"], fileSecurity: false) {
          _id name
        }
      }`,
      { variables: { bucketId: bucket, name: "GraphQL Schema Bucket" } },
    ),
    "storageCreateBucket",
    "bucket_create",
  );
  assert.equal(createdBucket._id, bucket);

  const upload = {
    query: `mutation Upload($bucketId: String!, $fileId: String!, $file: InputFile!) {
      storageCreateFile(bucketId: $bucketId, fileId: $fileId, file: $file) { _id name mimeType sizeOriginal }
    }`,
    variables: { bucketId: bucket, fileId, file: null },
  };
  const boundary = "----graphql-schema-proof";
  const multipartBody = [
    `--${boundary}`,
    'Content-Disposition: form-data; name="operations"',
    "",
    JSON.stringify(upload),
    `--${boundary}`,
    'Content-Disposition: form-data; name="map"',
    "",
    JSON.stringify({ 0: ["variables.file"] }),
    `--${boundary}`,
    'Content-Disposition: form-data; name="0"; filename="proof.txt"',
    "Content-Type: text/plain",
    "",
    fileBody,
    `--${boundary}--`,
    "",
  ].join("\r\n");
  const uploaded = field(
    await graphql(null, { body: multipartBody, contentType: `multipart/form-data; boundary=${boundary}` }),
    "storageCreateFile",
    "file_upload",
  );
  assert.equal(uploaded._id, fileId);
  assert.equal(uploaded.sizeOriginal, fileBody.length);

  const fetchedFile = field(
    await graphql(
      `query File($bucketId: String!, $fileId: String!) { storageGetFile(bucketId: $bucketId, fileId: $fileId) { _id name mimeType } }`,
      { variables: { bucketId: bucket, fileId } },
    ),
    "storageGetFile",
    "file_get",
  );
  assert.equal(fetchedFile._id, fileId);
  const files = field(
    await graphql(`query Files($bucketId: String!) { storageListFiles(bucketId: $bucketId, total: true) { total files { _id } } }`, {
      variables: { bucketId: bucket },
    }),
    "storageListFiles",
    "file_list",
  );
  assert.ok(files.files.some((entry) => entry._id === fileId));
  const download = await graphql(
    `query Download($bucketId: String!, $fileId: String!) { storageGetFileDownload(bucketId: $bucketId, fileId: $fileId) { status } }`,
    { variables: { bucketId: bucket, fileId } },
  );
  assert.equal(download.status, 200);
  assert.equal(download.text, fileBody, "download body is passed through");
  assert.match(download.contentType, /^text\/plain/);
  passed("storage_fields");

  // ---- functions and sites ------------------------------------------------

  const createdFunction = field(
    await graphql(
      `mutation Create($functionId: String!, $name: String!, $runtime: String!) {
        functionsCreate(functionId: $functionId, name: $name, runtime: $runtime) { _id name runtime enabled }
      }`,
      { variables: { functionId, name: "GraphQL Schema Function", runtime: "node-22" } },
    ),
    "functionsCreate",
    "function_create",
  );
  assert.equal(createdFunction._id, functionId);
  const functions = field(await graphql(`{ functionsList(total: true) { total functions { _id } } }`), "functionsList", "function_list");
  assert.ok(functions.functions.some((entry) => entry._id === functionId));
  const fetchedFunction = field(
    await graphql(`query Get($functionId: String!) { functionsGet(functionId: $functionId) { _id runtime } }`, {
      variables: { functionId },
    }),
    "functionsGet",
    "function_get",
  );
  assert.equal(fetchedFunction._id, functionId);
  const runtimes = field(await graphql(`{ functionsListRuntimes(total: true) { total runtimes { _id } } }`), "functionsListRuntimes", "function_runtimes");
  assert.ok(runtimes.total >= 1);

  const createdSite = field(
    await graphql(
      `mutation Create($siteId: String!, $name: String!, $framework: String!, $buildRuntime: String!) {
        sitesCreate(siteId: $siteId, name: $name, framework: $framework, buildRuntime: $buildRuntime) { _id name framework enabled }
      }`,
      { variables: { siteId, name: "GraphQL Schema Site", framework: "other", buildRuntime: "node-22" } },
    ),
    "sitesCreate",
    "site_create",
  );
  assert.equal(createdSite._id, siteId);
  const sites = field(await graphql(`{ sitesList(total: true) { total sites { _id } } }`), "sitesList", "site_list");
  assert.ok(sites.sites.some((entry) => entry._id === siteId));
  const fetchedSite = field(
    await graphql(`query Get($siteId: String!) { sitesGet(siteId: $siteId) { _id framework } }`, { variables: { siteId } }),
    "sitesGet",
    "site_get",
  );
  assert.equal(fetchedSite._id, siteId);
  const frameworks = field(await graphql(`{ sitesListFrameworks(total: true) { total frameworks { key } } }`), "sitesListFrameworks", "site_frameworks");
  assert.ok(frameworks.total >= 1);
  passed("functions_sites_fields");

  // ---- messaging ----------------------------------------------------------

  const provider = field(
    await graphql(
      `mutation Provider($providerId: String!, $name: String!) {
        messagingCreateFCMProvider(providerId: $providerId, name: $name, serviceAccountJSON: $serviceAccountJSON) {
          _id name provider type enabled
        }
      }`,
      {
        variables: {
          providerId: "graphql-schema-provider",
          name: "GraphQL Schema Provider",
          serviceAccountJSON: {
            type: "service_account",
            project_id: "graphql-schema",
            private_key_id: "key",
            private_key: "-----BEGIN PRIVATE KEY-----\nproof\n-----END PRIVATE KEY-----\n",
            client_email: "proof@example.test",
            client_id: "1",
            token_uri: "https://oauth2.googleapis.com/token",
          },
        },
      },
    ),
    "messagingCreateFCMProvider",
    "provider_create",
  );
  assert.equal(provider._id, "graphql-schema-provider");
  assert.equal(provider.type, "fcm");

  const topic = field(
    await graphql(
      `mutation Topic($topicId: String!, $name: String!, $subscribe: [String]) {
        messagingCreateTopic(topicId: $topicId, name: $name, subscribe: $subscribe) { _id name qos }
      }`,
      { variables: { topicId, name: "GraphQL Schema Topic", subscribe: ["any"] } },
    ),
    "messagingCreateTopic",
    "topic_create",
  );
  assert.equal(topic._id, topicId);
  const topics = field(await graphql(`{ messagingListTopics(total: true) { total topics { _id } } }`), "messagingListTopics", "topic_list");
  assert.ok(topics.topics.some((entry) => entry._id === topicId));
  const fetchedTopic = field(
    await graphql(`query Topic($topicId: String!) { messagingGetTopic(topicId: $topicId) { _id name } }`, { variables: { topicId } }),
    "messagingGetTopic",
    "topic_get",
  );
  assert.equal(fetchedTopic._id, topicId);
  const updatedTopic = field(
    await graphql(`mutation Topic($topicId: String!) { messagingUpdateTopic(topicId: $topicId, description: "updated") { _id description } }`, {
      variables: { topicId },
    }),
    "messagingUpdateTopic",
    "topic_update",
  );
  assert.equal(updatedTopic.description, "updated");

  const target = field(
    await graphql(
      `mutation Target($userId: String!, $targetId: String!, $identifier: String!) {
        usersCreateTarget(userId: $userId, targetId: $targetId, providerId: "email", providerType: "email", identifier: $identifier) {
          _id identifier providerType
        }
      }`,
      { variables: { userId: "graphql-schema-managed", targetId: "graphql-schema-target", identifier: "managed@example.test" } },
    ),
    "usersCreateTarget",
    "target_create",
  );
  assert.equal(target.providerType, "email");
  const message = field(
    await graphql(
      `mutation Message($messageId: String!, $subject: String!, $content: String!, $users: [String]) {
        messagingCreateEmail(messageId: $messageId, subject: $subject, content: $content, users: $users) {
          _id status
        }
      }`,
      { variables: { messageId: "graphql-schema-message", subject: "GraphQL", content: "Schema proof", users: ["graphql-schema-managed"] } },
    ),
    "messagingCreateEmail",
    "message_create",
  );
  assert.equal(message._id, "graphql-schema-message");
  const fetchedMessage = field(
    await graphql(`{ messagingGetMessage(messageId: "graphql-schema-message") { _id status } }`),
    "messagingGetMessage",
    "message_get",
  );
  assert.equal(fetchedMessage._id, "graphql-schema-message");
  passed("messaging_fields");

  // ---- project ------------------------------------------------------------

  const projectData = field(await graphql(`{ projectGet { _id name teamId } }`), "projectGet", "project_get");
  assert.equal(projectData._id, project);
  const keys = field(await graphql(`{ projectListKeys(total: true) { total keys { _id } } }`), "projectListKeys", "project_keys");
  assert.ok(keys.total >= 2);
  const createdKey = field(
    await graphql(
      `mutation Key($keyId: String!, $name: String!) {
        projectCreateKey(keyId: $keyId, name: $name, scopes: ["project.read"]) { _id name scopes }
      }`,
      { variables: { keyId: "graphql-schema-key", name: "GraphQL Schema Key" } },
    ),
    "projectCreateKey",
    "project_key_create",
  );
  assert.equal(createdKey._id, "graphql-schema-key");
  const prefs = field(
    await graphql(`mutation Prefs($prefs: Assoc!) { projectUpdatePrefs(prefs: $prefs) { data } }`, {
      variables: { prefs: { theme: "dark" } },
    }),
    "projectUpdatePrefs",
    "project_prefs_assoc_variable",
  );
  assert.equal(prefs.data.theme, "dark");
  const literalPrefs = field(
    await graphql(`mutation { projectUpdatePrefs(prefs: "{\\"theme\\":\\"light\\"}") { data } }`),
    "projectUpdatePrefs",
    "project_prefs_assoc_literal",
  );
  assert.equal(literalPrefs.data.theme, "light");
  const policies = field(
    await graphql(`{ projectListPolicies(total: true) { total policies { ... on PolicySessionDuration { _id duration } } } }`),
    "projectListPolicies",
    "project_policies",
  );
  assert.ok(policies.total >= 1);
  const policy = field(
    await graphql(`{ projectGetPolicy(policyId: "session-duration") { _id enabled } }`),
    "projectGetPolicy",
    "project_policy_get",
  );
  assert.equal(policy._id, "session-duration");
  passed("project_fields");

  // ---- ping (the reference's `/v1/ping` route) ----------------------------

  const ping = await graphql(`{ pingGet { status } }`);
  assert.equal(ping.status, 200);
  assert.equal(ping.text, "Pong!");
  assert.match(ping.contentType, /^text\/plain/);
  const pingCount = await db.prepare("SELECT json_extract(project_metadata,'$.pingCount') AS count FROM platform_projects WHERE id=?").bind(project).first("count");
  assert.equal(pingCount, 1, "first ping stores the counter");
  const pingEvents = await db.prepare("SELECT event FROM platform_outbox WHERE project_id=? AND event=?").bind(project, `projects.${project}.ping`).all();
  assert.equal(pingEvents.results.length, 1, "first ping emits projects.<id>.ping");
  const secondPing = await graphql(`{ pingGet { status } }`);
  assert.equal(secondPing.status, 200);
  assert.equal(secondPing.text, "Pong!");
  const pingEventsAfter = await db.prepare("SELECT event FROM platform_outbox WHERE project_id=? AND event=?").bind(project, `projects.${project}.ping`).all();
  assert.equal(pingEventsAfter.results.length, 1, "a later ping does not emit another event");
  passed("ping_field");

  // ---- handler-written responses ------------------------------------------

  const deletedRow = await graphql(
    `mutation Delete($databaseId: String!, $tableId: String!, $rowId: String!) {
      tablesDBDeleteRow(databaseId: $databaseId, tableId: $tableId, rowId: $rowId) { status }
    }`,
    { variables: { databaseId, tableId, rowId } },
  );
  assert.equal(deletedRow.status, 204);
  assert.equal(deletedRow.text, "");
  const deletedTopic = await graphql(`mutation Delete($topicId: String!) { messagingDeleteTopic(topicId: $topicId) { status } }`, {
    variables: { topicId },
  });
  assert.equal(deletedTopic.status, 204);
  assert.equal(deletedTopic.text, "");
  const deletedFunction = await graphql(`mutation Delete($functionId: String!) { functionsDelete(functionId: $functionId) { status } }`, {
    variables: { functionId },
  });
  assert.equal(deletedFunction.status, 204);
  passed("no_content_passthrough");

  // ---- errors -------------------------------------------------------------

  const unknown = await graphql(`{ graphqlSchemaMissingField }`);
  assert.equal(unknown.status, 200);
  assert.equal(unknown.json.data, undefined, "validation errors do not carry data");
  assert.match(unknown.json.errors[0].message, /Unknown field "graphqlSchemaMissingField" on type "Query"/);
  const syntax = await graphql(`{ usersList { total `);
  assert.equal(syntax.status, 200);
  assert.equal(syntax.json.data, undefined);
  assert.ok(Array.isArray(syntax.json.errors));
  const wrongVariable = await graphql(`query Wrong($userId: Int!) { usersGet(userId: $userId) { _id } }`, {
    variables: { userId: 7 },
  });
  assert.equal(wrongVariable.status, 200);
  assert.ok(wrongVariable.json.errors.length > 0);
  assert.equal(wrongVariable.json.data, undefined);
  const missingVariable = await graphql(`query Missing($userId: String!) { usersGet(userId: $userId) { _id } }`);
  assert.equal(missingVariable.status, 200);
  assert.ok(missingVariable.json.errors.length > 0);
  const missingArgument = await graphql(`{ usersGet { _id } }`);
  assert.equal(missingArgument.status, 200);
  assert.match(missingArgument.json.errors[0].message, /userId/);
  passed("validation_errors");

  const partial = await graphql(
    `query Partial($userId: String!) {
      found: localeGet { ip }
      missing: usersGet(userId: $userId) { _id }
    }`,
    { variables: { userId: "graphql-schema-does-not-exist" } },
  );
  assert.equal(partial.status, 200);
  assert.equal(typeof partial.json.data.found.ip, "string");
  assert.equal(partial.json.data.missing, null);
  assert.equal(partial.json.errors.length, 1);
  assert.deepEqual(partial.json.errors[0].path, ["missing"]);
  passed("partial_data_error_path");

  const denied = await graphql(
    `mutation Denied($databaseId: String!, $tableId: String!) {
      deniedRow: tablesDBCreateRow(databaseId: $databaseId, tableId: $tableId, rowId: "graphql-schema-denied", data: {tag: "x"}) { _id }
    }`,
    { variables: { databaseId, tableId }, key: readKey },
  );
  assert.equal(denied.status, 200);
  assert.equal(denied.json.data.deniedRow, null);
  assert.match(denied.json.errors[0].message, /missing scopes \(\["rows\.write"\]\)/);
  assert.deepEqual(denied.json.errors[0].path, ["deniedRow"]);
  const partialScopes = await graphql(
    `query Mixed($databaseId: String!, $tableId: String!) {
      allowed: tablesDBListRows(databaseId: $databaseId, tableId: $tableId) { total }
      forbidden: usersList { total }
    }`,
    { variables: { databaseId, tableId }, key: readKey },
  );
  assert.equal(partialScopes.status, 200);
  assert.equal(typeof partialScopes.json.data.allowed.total, "number");
  assert.equal(partialScopes.json.data.forbidden, null);
  assert.deepEqual(partialScopes.json.errors[0].path, ["forbidden"]);
  passed("scope_errors");

  const isolated = await graphql(`query Isolated($projectId: String!) { projectsGet(projectId: $projectId) { _id } }`, {
    variables: { projectId: other },
  });
  assert.equal(isolated.status, 200);
  assert.match(isolated.json.errors[0].message, /does not belong to this project/);
  assert.equal(isolated.json.data.projectsGet, null);
  const foreignKey = await graphql(`{ usersList { total } }`, { target: other, key: broadKey });
  assert.equal(foreignKey.status, 401);
  assert.equal(foreignKey.json.type, "user_unauthorized");
  assert.equal(foreignKey.json.data, undefined);
  passed("project_isolation");

  // ---- admin mode ---------------------------------------------------------

  const consoleSession = sessionCredential(consoleUser, consoleSecret);
  const admin = await graphql(`{ usersList(total: true) { total users { _id } } }`, {
    mode: "admin",
    session: consoleSession,
  });
  assert.equal(admin.status, 200, admin.text);
  assert.ok(admin.json.data.usersList.total >= 1, "admin reads the target project");
  const adminProject = await graphql(`{ projectGet { _id } }`, { mode: "admin", session: consoleSession });
  assert.equal(adminProject.json.data.projectGet._id, project, "admin mode survives into the REST resolver");
  const adminForeign = await graphql(`{ usersList { total } }`, {
    target: other,
    mode: "admin",
    session: consoleSession,
  });
  assert.equal(adminForeign.status, 401);
  assert.equal(adminForeign.json.type, "user_unauthorized");
  const adminConsole = await graphql(`{ usersList { total } }`, {
    target: consoleProject,
    mode: "admin",
    session: consoleSession,
  });
  assert.equal(adminConsole.status, 400);
  assert.equal(adminConsole.json.type, "general_bad_request");
  assert.equal(adminConsole.json.message, "Admin mode is not allowed for console project");
  const plainSession = field(
    await graphql(
      `mutation Session($email: String!, $password: String!) {
        accountCreateEmailPasswordSession(email: $email, password: $password) { _id userId }
      }`,
      { variables: { email: accountEmail, password: accountPassword }, key: null, target: project },
    ),
    "accountCreateEmailPasswordSession",
    "plain_session",
  );
  assert.equal(plainSession.userId, "graphql-schema-account");
  const plainAdmin = await graphql(`{ usersList { total } }`, { mode: "admin", cookie });
  assert.equal(plainAdmin.status, 401);
  assert.equal(plainAdmin.json.type, "user_unauthorized");
  passed("mode_admin");

  // ---- transports ---------------------------------------------------------

  const get = await graphql(
    "query Get($total: Boolean = false) { codes: localeListCodes(total: $total) { total } }",
    { method: "GET", operationName: "Get" },
  );
  const getData = success(get, "get_transport");
  assert.equal(getData.codes.total, 0);
  const getMutation = await graphql("mutation { accountCreateAnonymousSession { current } }", { method: "GET", key: null });
  assert.equal(getMutation.status, 405);
  assert.equal(getMutation.json.type, "graphql_method_unsupported");
  assert.equal(getMutation.headers.get("allow"), "POST");
  const legacyPath = await graphql(`{ pingGet { status } }`, { path: "/v1/graphql/mutation", method: "GET" });
  assert.equal(legacyPath.status, 404);
  assert.equal(legacyPath.json.type, "general_route_not_found");

  const batch = await graphql(null, {
    body: JSON.stringify([
      { query: `{ a: localeListCodes(total: false) { total } }` },
      { query: `{ b: localeListCodes(total: false) { total } }` },
    ]),
  });
  assert.equal(batch.status, 200);
  assert.ok(Array.isArray(batch.json));
  assert.equal(batch.json.length, 2);
  assert.equal(batch.json[0].data.a.total, 0);
  assert.equal(batch.json[1].data.b.total, 0);
  const tooMany = await graphql(null, {
    body: JSON.stringify(Array.from({ length: 11 }, () => ({ query: `{ __typename }` }))),
  });
  assert.equal(tooMany.status, 400);
  assert.equal(tooMany.json.type, "graphql_too_many_queries");
  const emptyBatch = await graphql(null, { body: JSON.stringify([]) });
  assert.equal(emptyBatch.status, 400);
  assert.equal(emptyBatch.json.type, "graphql_no_query");
  const singleBatch = await graphql(null, { body: JSON.stringify([{ query: `{ __typename }` }]) });
  assert.equal(singleBatch.status, 200);
  assert.equal(Array.isArray(singleBatch.json), false);
  assert.equal(singleBatch.json.data.__typename, "Query");
  passed("batch_transport");

  const sdk = await graphql(null, {
    sdk: true,
    body: JSON.stringify({ query: { query: `{ __typename }` } }),
  });
  assert.equal(sdk.status, 200);
  assert.equal(sdk.json.data.__typename, "Query");
  const applicationGraphql = await graphql(null, {
    contentType: "application/graphql",
    raw: `{ __typename }`,
  });
  assert.equal(applicationGraphql.status, 200);
  assert.equal(applicationGraphql.json.data.__typename, "Query");
  const noQuery = await graphql(null, { body: JSON.stringify({}) });
  assert.equal(noQuery.status, 400);
  assert.equal(noQuery.json.type, "graphql_no_query");
  passed("content_types");

  // ---- route-wide field sweep --------------------------------------------

  const shape = success(
    await graphql(
      `{
        query: __type(name: "Query") { fields { name args { name type { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
        mutation: __type(name: "Mutation") { fields { name args { name type { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
      }`,
      { target: sweep, key: sweepKey },
    ),
    "sweep_introspection",
  );
  const fields = [
    ...shape.query.fields.map((entry) => ({ ...entry, mutation: false })),
    ...shape.mutation.fields.map((entry) => ({ ...entry, mutation: true })),
  ];
  const typeString = (type) => {
    if (type.kind === "NON_NULL") return typeString(type.ofType) + "!";
    if (type.kind === "LIST") return "[" + typeString(type.ofType) + "]";
    return type.name;
  };
  const argumentValue = (type) => {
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
  };
  const operation = (entry) => {
    const variables = {};
    const definitions = [];
    const args = [];
    for (const argument of entry.args) {
      if (argument.type.kind !== "NON_NULL") continue;
      const value = argumentValue(argument.type);
      if (value === undefined) return null;
      const name = "v" + definitions.length;
      variables[name] = value;
      definitions.push("$" + name + ": " + typeString(argument.type));
      args.push(argument.name + ": $" + name);
    }
    return {
      variables,
      query:
        (entry.mutation ? "mutation" : "query") +
        " Sweep" + (definitions.length ? "(" + definitions.join(", ") + ")" : "") +
        " { field: " + entry.name + (args.length ? "(" + args.join(", ") + ")" : "") + " { __typename } }",
    };
  };
  const unsupported = [];
  for (const entry of fields) {
    const request = operation(entry);
    if (!request) continue;
    const result = await graphql(request.query, { variables: request.variables, target: sweep, key: sweepKey });
    const messages = (result.json?.errors ?? []).map((error) => error.message);
    if (messages.includes(UNSUPPORTED)) unsupported.push(entry.name);
  }
  assert.deepEqual(unsupported, [], "no advertised field refuses with general_feature_unsupported");
  assert.ok(fields.length >= 700, "the schema advertises the reference surface");
  passed("route_wide_field_sweep");

  process.stdout.write(
    JSON.stringify({ suite: "graphql-schema-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}