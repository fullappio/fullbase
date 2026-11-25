// Permissions and team-role proof.
//
// Boots the Worker on a freshly migrated local D1 and checks the reference
// grammar end to end:
//
//   * every built-in role form: any, guests, users, users/{verified,unverified},
//     user:{id}[/{verified,unverified}], team:{id}, team:{id}/{role},
//     member:{id} and label:{label};
//   * the rejected forms: wildcard, the removed role: prefix, unknown names,
//     missing identifiers, forbidden dimensions and malformed label identifiers;
//   * the label identifier cap (36 alphanumeric chars) and the role dimension cap
//     (81 key chars); the 63-char `Utopia\Validator\Label` is the DNS label, not
//     the role label, and is checked separately in the grammar tests;
//   * the 100-entry cap on a record ACL and on a team membership role list;
//   * write() aggregation, duplicate removal and input order;
//   * the ACL matrix for a guest, a verified user, an unverified user, a team
//     member, an outsider and a project key;
//   * the project key as a privileged server credential: it reads a record whose
//     ACL names nobody, while every session and the guest still obey the ACL.
//
// Usage, after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/permissions-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-permissions-state
//
// Without arguments it runs only the grammar matrix: it compiles
// `crates/fullboard/worker/src/permissions/grammar.rs` as a standalone test
// binary, so the role/permission rules and their exact messages are proven even
// while another module leaves the Worker crate uncompilable.
//
//   node crates/fullboard/migration/fixtures/permissions-proof.mjs
//
// The fixture directory is applied to the state before the Worker starts, so the
// run does not depend on a pre-populated database.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const arguments_ = process.argv.slice(2);
const [bundle, dataDirectory] = arguments_;
if (arguments_.length !== 0 && arguments_.length !== 2) {
  throw new Error(
    "Usage: node permissions-proof.mjs [<worker bundle directory> <local D1 persistence directory>]",
  );
}
if (arguments_.length === 0) {
  runGrammarProof();
  process.exit(0);
}

function runGrammarProof() {
  const directory = mkdtempSync(resolve(tmpdir(), "permissions-proof-"));
  try {
    const binary = resolve(directory, "grammar-test");
    execFileSync(
      "rustup",
      [
        "run",
        "1.99.1",
        "rustc",
        "--edition",
        "2024",
        "--test",
        resolve(here, "../../worker/src/permissions/grammar.rs"),
        "-o",
        binary,
      ],
      { stdio: "inherit" },
    );
    const output = execFileSync(binary, ["--test-threads=1"], { encoding: "utf8" });
    const tests = [...output.matchAll(/^test (.+) \.\.\. ok$/gm)].map((match) => match[1]);
    if (tests.length === 0) {
      throw new Error(`the grammar test binary reported no passing tests:\n${output}`);
    }
    process.stdout.write(
      JSON.stringify({
        suite: "permissions-proof",
        mode: "grammar",
        status: "passed",
        scenarios: tests.map((name) => `permissions-proof:${name}`),
      }) + "\n",
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const project = "permissions-proof";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const signingKey = "synthetic-permissions-proof-instance-key";
const key = "standard_permissions_proof_operator";
const keyDigest = sha256(key);
const scenarios = [];
const passed = (scenario) => scenarios.push(`permissions-proof:${scenario}`);

// A separate state per run: a previous failure must not leak rows into this one.
rmSync(dataDirectory, { recursive: true, force: true });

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
    queueProducers: { EVENTS: "permissions-proof-events" },
    queueConsumers: { "permissions-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: signingKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

const operatorScopes = [
  "project.read",
  "databases.read",
  "databases.write",
  "collections.read",
  "collections.write",
  "documents.read",
  "documents.write",
  "tables.read",
  "tables.write",
  "rows.read",
  "rows.write",
  "teams.read",
  "teams.write",
];

const secrets = {
  verified: "synthetic-permissions-verified-session",
  unverified: "synthetic-permissions-unverified-session",
  member: "synthetic-permissions-member-session",
  outsider: "synthetic-permissions-outsider-session",
};

function profile(id, { verified = false, labels = [] } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email: `${id}@example.test`,
    emailVerification: verified,
    phone: "",
    phoneVerification: false,
    labels,
    status: true,
    mfa: false,
    prefs: {},
    impersonator: false,
  };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);

  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const exec = (sql, ...values) => stmt(sql, ...values).run();

  async function request(method, path, options = {}) {
    const { session, key: credential, body, headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (credential) merged["x-appwrite-key"] = credential;
    if (session) merged["x-appwrite-session"] = session;
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
    const text = await response.text();
    let json = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {
      json = null;
    }
    return { status: response.status, headers: response.headers, text, json };
  }

  function expect(response, status, type, label) {
    assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
    if (type) {
      assert.equal(response.json?.type, type, `${label}: expected type ${type}, got ${JSON.stringify(response.json)}`);
    }
    passed(label);
    return response;
  }

  // ---- fixtures -----------------------------------------------------------

  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
    project,
  );
  await exec(
    "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,NULL,?,?,0)",
    project,
    keyDigest,
    JSON.stringify(operatorScopes),
    "operator",
    JSON.stringify({ $id: "operator", name: "operator", accessedAt: "", sdks: [] }),
  );

  async function seedUser(id, options = {}) {
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
      project,
      id,
      JSON.stringify(profile(id, options)),
      `${id}@example.test`,
    );
  }

  async function seedSession(id, secret) {
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      project,
      id,
      `${id}-session`,
      sha256(secret),
      now - 60_000,
      now + 86_400_000,
    );
    return sessionCredential(id, secret);
  }

  await seedUser("perm-verified", { verified: true, labels: ["admin"] });
  await seedUser("perm-unverified");
  await seedUser("perm-member", { verified: true });
  await seedUser("perm-outsider", { verified: true });

  const verified = await seedSession("perm-verified", secrets.verified);
  const unverified = await seedSession("perm-unverified", secrets.unverified);
  const member = await seedSession("perm-member", secrets.member);
  const outsider = await seedSession("perm-outsider", secrets.outsider);

  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    project,
    "perm-team",
    "Permissions team",
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    project,
    "perm-membership",
    "perm-team",
    "perm-member",
    JSON.stringify(["editor"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );

  // ---- schema -------------------------------------------------------------

  expect(
    await request("POST", "/v1/databases", { key, body: { databaseId: "perm-db", name: "Permissions" } }),
    201,
    null,
    "database_created",
  );
  expect(
    await request("POST", "/v1/databases/perm-db/collections", {
      key,
      body: { collectionId: "perm-collection", name: "Permissions", documentSecurity: true, permissions: [] },
    }),
    201,
    null,
    "collection_created",
  );
  expect(
    await request("POST", "/v1/databases/perm-db/collections/perm-collection/attributes/string", {
      key,
      body: { key: "name", size: 64, required: false },
    }),
    202,
    null,
    "name_attribute_created",
  );
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const attribute = await request("GET", "/v1/databases/perm-db/collections/perm-collection/attributes/name", { key });
    if (attribute.status === 200 && attribute.json?.status === "available") break;
    if (attribute.json?.status === "failed") {
      throw new Error(`name attribute failed: ${attribute.text}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 25));
  }

  // ---- valid roles --------------------------------------------------------

  const validRoles = [
    'read("any")',
    'read("guests")',
    'read("users")',
    'read("users/verified")',
    'read("users/unverified")',
    'read("user:perm-verified")',
    'read("user:perm-verified/verified")',
    'read("team:perm-team")',
    'read("team:perm-team/editor")',
    'read("team:perm-team/project-perm-db-developer")',
    'read("member:perm-membership")',
    'read("label:Admin123")',
    'read("label:Feature2")',
    `read("label:${"a".repeat(36)}")`,
  ];
  const valid = await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
    key,
    body: { documentId: "valid-roles", data: { name: "valid-roles" }, permissions: validRoles },
  });
  expect(valid, 201, null, "valid_role_forms_accepted");
  assert.deepEqual(valid.json.$permissions, validRoles, "the valid role spellings are stored in input order");

  // ---- invalid roles ------------------------------------------------------

  const invalidRoles = [
    ["wildcard", 'read("*")'],
    ["role_prefix", 'read("role:guest")'],
    ["unknown", 'read("invited")'],
    ["missing_user_id", 'read("user:")'],
    ["empty_user_id", 'read("user:0")'],
    ["forbidden_any_id", 'read("any:abc")'],
    ["forbidden_any_dimension", 'read("any/verified")'],
    ["bad_user_dimension", 'read("user:abc/admin")'],
    ["bad_label_hyphen", 'read("label:my-label")'],
    ["bad_label_underscore", 'read("label:admin_user")'],
    ["label_too_long", `read("label:${"a".repeat(37)}")`],
    ["member_dimension", 'read("member:perm-membership/admin")'],
    ["team_dimension_too_long", `read("team:perm-team/${"d".repeat(82)}")`],
    ["two_dimensions", 'read("team:perm-team/editor/extra")'],
    ["bad_permission_type", 'fetch("any")'],
    ["bad_permission_format", "read"],
  ];
  for (const [label, permission] of invalidRoles) {
    expect(
      await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
        key,
        body: { documentId: `invalid-${label}`, data: { name: label }, permissions: [permission] },
      }),
      400,
      "general_argument_invalid",
      `invalid_${label}_refused`,
    );
  }

  // ---- ACL matrix ---------------------------------------------------------

  const documents = [
    ["doc-any", ['read("any")']],
    ["doc-guests", ['read("guests")']],
    ["doc-users", ['read("users")']],
    ["doc-verified", ['read("users/verified")']],
    ["doc-unverified", ['read("users/unverified")']],
    ["doc-user", ['read("user:perm-verified")']],
    ["doc-team", ['read("team:perm-team")']],
    ["doc-team-role", ['read("team:perm-team/editor")']],
    ["doc-label", ['read("label:admin")']],
    ["doc-member", ['read("member:perm-membership")']],
    ["doc-private", []],
    ["doc-nobody", ['read("user:nobody")']],
  ];
  for (const [id, permissions] of documents) {
    expect(
      await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
        key,
        body: { documentId: id, data: { name: id }, permissions },
      }),
      201,
      null,
      `document_created_${id}`,
    );
  }

  const read = (id, session) =>
    request("GET", `/v1/databases/perm-db/collections/perm-collection/documents/${id}`, { session });

  const expected = {
    guest: new Set(["doc-any", "doc-guests"]),
    verified: new Set(["doc-any", "doc-users", "doc-verified", "doc-user", "doc-label"]),
    unverified: new Set(["doc-any", "doc-users", "doc-unverified"]),
    member: new Set(["doc-any", "doc-users", "doc-verified", "doc-team", "doc-team-role", "doc-member"]),
    outsider: new Set(["doc-any", "doc-users", "doc-verified"]),
  };
  const actors = { guest: undefined, verified, unverified, member, outsider };
  for (const [actor, allowed] of Object.entries(expected)) {
    for (const [id] of documents) {
      const response = await read(id, actors[actor]);
      if (allowed.has(id)) {
        expect(response, 200, null, `${actor}_reads_${id}`);
      } else {
        expect(response, 404, "document_not_found", `${actor}_denied_${id}`);
      }
    }
  }

  // The project key is privileged: every record, including one whose ACL names
  // nobody, is readable. Guests and sessions still obey the same ACL.
  for (const [id] of documents) {
    expect(
      await request("GET", `/v1/databases/perm-db/collections/perm-collection/documents/${id}`, { key }),
      200,
      null,
      `key_reads_${id}`,
    );
  }

  // ---- dedupe and order ---------------------------------------------------

  const aggregated = await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
    key,
    body: {
      documentId: "doc-dedupe",
      data: { name: "doc-dedupe" },
      permissions: ['read("users")', 'write("users")', 'read("users")', 'update("users")'],
    },
  });
  expect(aggregated, 201, null, "duplicate_permissions_accepted_and_deduped");
  assert.deepEqual(
    aggregated.json.$permissions,
    ['read("users")', 'update("users")', 'delete("users")'],
    "read() keeps its first position; write() expands in place and duplicates are dropped",
  );

  const resource = await request("POST", "/v1/databases/perm-db/collections", {
    key,
    body: { collectionId: "perm-resource", name: "Resource", documentSecurity: false, permissions: ['write("users")'] },
  });
  expect(resource, 201, null, "collection_write_grant_accepted");
  assert.deepEqual(
    resource.json.$permissions,
    ['create("users")', 'update("users")', 'delete("users")'],
    "a collection write() grant expands to create, update and delete",
  );

  // ---- limits -------------------------------------------------------------

  const hundred = await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
    key,
    body: {
      documentId: "doc-hundred",
      data: { name: "doc-hundred" },
      permissions: Array.from({ length: 100 }, () => 'read("any")'),
    },
  });
  expect(hundred, 201, null, "hundred_permissions_accepted");
  assert.deepEqual(hundred.json.$permissions, ['read("any")'], "the hundred duplicates collapse to one grant");

  expect(
    await request("POST", "/v1/databases/perm-db/collections/perm-collection/documents", {
      key,
      body: {
        documentId: "doc-hundred-one",
        data: { name: "doc-hundred-one" },
        permissions: Array.from({ length: 101 }, () => 'read("any")'),
      },
    }),
    400,
    "general_argument_invalid",
    "hundred_one_permissions_refused",
  );

  // Team membership roles are an ArrayList(new Key(maxLength: 81), 100): any key
  // characters, not the role grammar.
  const teamRoles = (count, length) =>
    Array.from({ length: count }, (_, index) => `${index}`.padEnd(length, "r"));
  const membership = (roles) =>
    request("PATCH", "/v1/teams/perm-team/memberships/perm-membership", { key, body: { roles } });

  expect(await membership(teamRoles(100, 3)), 200, null, "hundred_team_roles_accepted");
  expect(
    await membership(teamRoles(81, 1).map((role) => role.padEnd(81, "x"))),
    200,
    null,
    "eighty_one_char_team_role_accepted",
  );
  expect(
    await membership(["a".repeat(82)]),
    400,
    "general_argument_invalid",
    "eighty_two_char_team_role_refused",
  );
  expect(await membership(teamRoles(101, 3)), 400, "general_argument_invalid", "hundred_one_team_roles_refused");

  // Restore the role the record names, then re-read it: `team:{id}/{role}`
  // grants follow the membership roles stored at request time.
  expect(await membership(["editor"]), 200, null, "editor_role_restored");
  expect(
    await request("GET", "/v1/databases/perm-db/collections/perm-collection/documents/doc-team-role", {
      session: member,
    }),
    200,
    null,
    "member_still_reads_team_role_record",
  );
  expect(
    await request("GET", "/v1/databases/perm-db/collections/perm-collection/documents/doc-team-role", {
      session: outsider,
    }),
    404,
    "document_not_found",
    "outsider_denied_team_role_record",
  );

  process.stdout.write(
    JSON.stringify({ suite: "permissions-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}