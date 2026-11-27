// Usage: node crates/fullboard/migration/fixtures/storage-acl-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node storage-acl-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const bundleEntry = resolve(bundle, "index.js");
const project = "storage-acl";
const otherProject = "storage-acl-other";
const key = "standard_synthetic_storage_acl_key";
const otherKey = "standard_synthetic_storage_acl_other_key";
const wrongKey = "standard_synthetic_storage_acl_wrong_key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-acl-proof:" + scenario, status: "passed" });

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: bundleEntry },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: resolve(bundle),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "storage-acl-events" },
    queueConsumers: { "storage-acl-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-storage-acl-key",
    },
  }),
);

let db;

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

function credential(user, secret) {
  return Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

const cookieName = "a_session_" + project;
const actors = {
  admin: { "x-appwrite-key": key },
  guest: {},
  alice: { cookie: `${cookieName}=${credential("alice", "acl-alice-secret")}` },
  bob: { cookie: `${cookieName}=${credential("bob", "acl-bob-secret")}` },
  dave: { cookie: `${cookieName}=${credential("dave", "acl-dave-secret")}` },
  aliceExpired: { cookie: `${cookieName}=${credential("alice", "acl-alice-expired-secret")}` },
  otherSession: { cookie: `${cookieName}=${credential("eve", "acl-eve-secret")}` },
  malformedSession: { cookie: `${cookieName}=not-base64` },
  wrongKey: { "x-appwrite-key": wrongKey },
  otherProjectKey: { "x-appwrite-key": otherKey },
};

async function raw(actor, method, path, { body, contentType, json, headers = {} } = {}) {
  const merged = { "x-appwrite-project": project, ...headers, ...actor };
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    merged["content-type"] = contentType;
  }
  return runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: merged, body });
}

async function expect(actor, method, path, status = 200, options = {}) {
  const response = await raw(actors[actor], method, path, options);
  const body = Buffer.from(await response.arrayBuffer());
  if (response.status !== status) {
    throw new Error(`${actor} ${method} ${path}: expected ${status}, got ${response.status}: ${body.toString()}`);
  }
  return { response, body };
}

async function jsonRequest(actor, method, path, { status = 200, ...options } = {}) {
  const { body } = await expect(actor, method, path, status, options);
  return body.length ? JSON.parse(body.toString()) : null;
}

function permission(action, role) {
  return `${action}("${role}")`;
}

let uploadSequence = 0;
function multipartBody(filename, bytes, fields) {
  uploadSequence += 1;
  const boundary = "fullboard-storage-acl-" + uploadSequence;
  const parts = Object.entries(fields).map(
    ([name, value]) =>
      Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="${name}"\r\n\r\n${value}\r\n`),
  );
  parts.push(
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
  );
  parts.push(bytes, Buffer.from(`\r\n--${boundary}--\r\n`));
  return { body: Buffer.concat(parts), contentType: `multipart/form-data; boundary=${boundary}` };
}

async function upload(bucket, actor, filename, bytes, { fileId, permissions = [], status = 201 } = {}) {
  uploadSequence += 1;
  fileId ??= "acl-file-" + uploadSequence;
  const fields = { fileId };
  permissions.forEach((value, index) => {
    fields[`permissions[${index}]`] = value;
  });
  const { body, contentType } = multipartBody(filename, bytes, fields);
  const response = await raw(actors[actor], "POST", `/storage/buckets/${bucket}/files`, { body, contentType });
  const text = Buffer.from(await response.arrayBuffer()).toString();
  if (response.status !== status) {
    throw new Error(`upload ${fileId}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { fileId, model: text ? JSON.parse(text) : null };
}

async function createBucket(bucketId, { permissions = [], fileSecurity = false } = {}) {
  await jsonRequest("admin", "DELETE", "/storage/buckets/" + bucketId, { status: 204 }).catch(() => undefined);
  return jsonRequest("admin", "POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId,
      name: "ACL proof " + bucketId,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity,
      transformations: true,
      permissions,
    },
  });
}

async function fileIds(actor, bucket) {
  const list = await jsonRequest(actor, "GET", `/storage/buckets/${bucket}/files`);
  return list.files.map((file) => file.$id).sort();
}

const plaintext = Buffer.from(
  Array.from({ length: 64 }, (_, index) => `acl row ${index}: the quick brown fox jumps over the lazy dog\n`).join(""),
);

try {
  db = await runtime.getD1Database("PLATFORM");
  const stamp = new Date().toISOString();
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(otherProject),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?,?,?)")
      .bind(
        project,
        digest(key),
        JSON.stringify(["files.read", "files.write", "buckets.read", "buckets.write", "tokens.read", "tokens.write"]),
      ),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?,?,?)")
      .bind(otherProject, digest(otherKey), JSON.stringify(["files.read", "files.write"])),
  ]);

  const profile = JSON.stringify({ emailVerification: true, phoneVerification: false });
  for (const user of ["alice", "bob", "dave", "eve"]) {
    const target = user === "eve" ? otherProject : project;
    await db
      .prepare(
        "INSERT OR IGNORE INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(target, user, profile)
      .run();
  }
  for (const [user, session, secret, expires] of [
    ["alice", "alice-session", "acl-alice-secret", Date.now() + 3_600_000],
    ["bob", "bob-session", "acl-bob-secret", Date.now() + 3_600_000],
    ["dave", "dave-session", "acl-dave-secret", Date.now() + 3_600_000],
    ["alice", "alice-expired-session", "acl-alice-expired-secret", Date.now() - 1_000],
    ["eve", "eve-session", "acl-eve-secret", Date.now() + 3_600_000],
  ]) {
    const target = user === "eve" ? otherProject : project;
    await db
      .prepare(
        "INSERT OR IGNORE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) " +
          "VALUES(?,?,?,?,?,?,1)",
      )
      .bind(target, user, session, digest(secret), Date.now(), expires)
      .run();
  }
  await db
    .prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)")
    .bind(project, "red", "Red team", stamp, stamp)
    .run();
  for (const [id, user, roles] of [
    ["red-alice", "alice", ["admin"]],
    ["red-dave", "dave", ["viewer"]],
  ]) {
    await db
      .prepare(
        "INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) " +
          "VALUES(?,?,?,?,?,1,?,?,?)",
      )
      .bind(project, id, "red", user, JSON.stringify(roles), stamp, stamp, stamp)
      .run();
  }

  await createBucket("acl-any", {
    permissions: [
      permission("read", "any"),
      permission("create", "any"),
      permission("update", "any"),
      permission("delete", "any"),
    ],
  });
  await createBucket("acl-users", {
    permissions: [
      permission("read", "users"),
      permission("create", "users"),
      permission("update", "users"),
      permission("delete", "users"),
    ],
  });
  await createBucket("acl-user", {
    permissions: [
      permission("read", "user:alice"),
      permission("create", "user:alice"),
      permission("update", "user:alice"),
      permission("delete", "user:alice"),
    ],
  });
  await createBucket("acl-team", {
    permissions: [
      permission("read", "team:red"),
      permission("create", "team:red"),
      permission("update", "team:red"),
      permission("delete", "team:red"),
    ],
  });
  await createBucket("acl-team-role", { permissions: [permission("read", "team:red/admin")] });
  await createBucket("acl-files", { fileSecurity: true });

  // Bucket ACL: any -> guest, users -> any signed-in user, user -> alice,
  // team -> every red member, team role -> red admins only.
  await upload("acl-any", "guest", "guest.txt", plaintext, { fileId: "any-guest" });
  await expect("guest", "GET", "/storage/buckets/acl-any/files/any-guest", 200);
  const anyDownload = await expect("guest", "GET", "/storage/buckets/acl-any/files/any-guest/download");
  assert.ok(anyDownload.body.equals(plaintext), "guest reads its any-bucket upload");
  await expect("guest", "GET", "/storage/buckets/acl-any/files/any-guest/view", 206, {
    headers: { range: "bytes=0-9" },
  });
  await expect("guest", "PUT", "/storage/buckets/acl-any/files/any-guest", 200, {
    json: { name: "renamed.txt" },
  });
  await expect("guest", "DELETE", "/storage/buckets/acl-any/files/any-guest", 204);
  passed("bucket_any_matrix");

  await upload("acl-users", "admin", "users.txt", plaintext, { fileId: "users-file" });
  for (const actor of ["alice", "bob", "dave"]) {
    await expect(actor, "GET", "/storage/buckets/acl-users/files/users-file", 200);
  }
  const usersRange = await expect("bob", "GET", "/storage/buckets/acl-users/files/users-file/view", 206, {
    headers: { range: "bytes=11-30" },
  });
  assert.ok(usersRange.body.equals(plaintext.subarray(11, 31)));
  // A bucket ACL denial carries Utopia's Authorization description, exactly as
  // the reference words it (captured from the frozen reference in the A/B run).
  const guestDenied = await expect("guest", "GET", "/storage/buckets/acl-users/files/users-file", 401);
  const guestError = JSON.parse(guestDenied.body.toString());
  assert.equal(guestError.type, "user_unauthorized");
  assert.equal(
    guestError.message,
    'Missing "read" permission for role "users". Only "["any","guests"]" scopes are allowed and "["users"]" was given.',
  );
  const deniedGuestUpload = multipartBody("guest.txt", plaintext, { fileId: "users-guest" });
  await expect("guest", "POST", "/storage/buckets/acl-users/files", 401, deniedGuestUpload);
  await expect("alice", "PUT", "/storage/buckets/acl-users/files/users-file", 200, {
    json: { name: "users-renamed.txt" },
  });
  await upload("acl-users", "admin", "users-delete.txt", plaintext, { fileId: "users-delete" });
  await expect("bob", "DELETE", "/storage/buckets/acl-users/files/users-delete", 204);
  passed("bucket_users_matrix");

  await upload("acl-user", "admin", "user.txt", plaintext, { fileId: "user-file" });
  await expect("alice", "GET", "/storage/buckets/acl-user/files/user-file", 200);
  const bobDenied = await expect("bob", "GET", "/storage/buckets/acl-user/files/user-file", 401);
  assert.equal(
    JSON.parse(bobDenied.body.toString()).message,
    'Missing "read" permission for role "user:alice". Only "["any","users","user:bob","user:bob\\/verified","users\\/verified"]" scopes are allowed and "["user:alice"]" was given.',
  );
  await expect("guest", "GET", "/storage/buckets/acl-user/files/user-file", 401);
  await expect("alice", "PUT", "/storage/buckets/acl-user/files/user-file", 200, {
    json: { name: "user-renamed.txt" },
  });
  await expect("bob", "DELETE", "/storage/buckets/acl-user/files/user-file", 401);
  await expect("alice", "DELETE", "/storage/buckets/acl-user/files/user-file", 204);
  passed("bucket_user_matrix");

  await upload("acl-team", "admin", "team.txt", plaintext, { fileId: "team-file" });
  await expect("alice", "GET", "/storage/buckets/acl-team/files/team-file", 200);
  await expect("dave", "GET", "/storage/buckets/acl-team/files/team-file", 200);
  await expect("bob", "GET", "/storage/buckets/acl-team/files/team-file", 401);
  await expect("guest", "GET", "/storage/buckets/acl-team/files/team-file", 401);
  await upload("acl-team", "alice", "alice.txt", plaintext, { fileId: "team-alice" });
  const deniedTeamUpload = multipartBody("bob.txt", plaintext, { fileId: "team-bob" });
  await expect("bob", "POST", "/storage/buckets/acl-team/files", 401, deniedTeamUpload);
  await expect("alice", "DELETE", "/storage/buckets/acl-team/files/team-alice", 204);
  passed("bucket_team_matrix");

  await upload("acl-team-role", "admin", "role.txt", plaintext, { fileId: "team-role-file" });
  await expect("alice", "GET", "/storage/buckets/acl-team-role/files/team-role-file", 200);
  const daveDenied = await expect("dave", "GET", "/storage/buckets/acl-team-role/files/team-role-file", 401);
  assert.equal(
    JSON.parse(daveDenied.body.toString()).message,
    'Missing "read" permission for role "team:red/admin". Only "["any","users","user:dave","user:dave\\/verified","users\\/verified","team:red","member:red-dave","team:red\\/viewer"]" scopes are allowed and "["team:red\\/admin"]" was given.',
  );
  await expect("bob", "GET", "/storage/buckets/acl-team-role/files/team-role-file", 401);
  passed("bucket_team_role_matrix");

  // File ACL: the bucket has no permissions and fileSecurity is on, so only
  // the file's own grants decide, per action.
  await upload("acl-files", "admin", "any.txt", plaintext, {
    fileId: "file-any",
    permissions: [permission("read", "any"), permission("update", "any"), permission("delete", "any")],
  });
  await upload("acl-files", "admin", "users.txt", plaintext, {
    fileId: "file-users",
    permissions: [permission("read", "users")],
  });
  await upload("acl-files", "admin", "alice.txt", plaintext, {
    fileId: "file-user",
    permissions: [permission("read", "user:alice")],
  });
  await upload("acl-files", "admin", "bob.txt", plaintext, {
    fileId: "file-bob",
    permissions: [permission("read", "user:bob")],
  });
  await upload("acl-files", "admin", "team.txt", plaintext, {
    fileId: "file-team",
    permissions: [permission("read", "team:red")],
  });
  await upload("acl-files", "admin", "role.txt", plaintext, {
    fileId: "file-team-role",
    permissions: [permission("read", "team:red/admin")],
  });
  await upload("acl-files", "admin", "edit.txt", plaintext, {
    fileId: "file-team-edit",
    permissions: [permission("read", "team:red"), permission("update", "team:red"), permission("delete", "team:red")],
  });

  for (const actor of ["guest", "alice", "bob", "dave"]) {
    await expect(actor, "GET", "/storage/buckets/acl-files/files/file-any", 200);
  }
  await expect("guest", "GET", "/storage/buckets/acl-files/files/file-any/download", 200);
  for (const actor of ["alice", "bob", "dave"]) {
    await expect(actor, "GET", "/storage/buckets/acl-files/files/file-users", 200);
  }
  await expect("guest", "GET", "/storage/buckets/acl-files/files/file-users", 404);
  await expect("alice", "GET", "/storage/buckets/acl-files/files/file-user", 200);
  await expect("bob", "GET", "/storage/buckets/acl-files/files/file-user", 404);
  await expect("guest", "GET", "/storage/buckets/acl-files/files/file-user", 404);
  await expect("bob", "GET", "/storage/buckets/acl-files/files/file-bob", 200);
  await expect("alice", "GET", "/storage/buckets/acl-files/files/file-bob", 404);
  await expect("alice", "GET", "/storage/buckets/acl-files/files/file-team", 200);
  await expect("dave", "GET", "/storage/buckets/acl-files/files/file-team", 200);
  await expect("bob", "GET", "/storage/buckets/acl-files/files/file-team", 404);
  await expect("alice", "GET", "/storage/buckets/acl-files/files/file-team-role", 200);
  await expect("dave", "GET", "/storage/buckets/acl-files/files/file-team-role", 404);
  await expect("bob", "GET", "/storage/buckets/acl-files/files/file-team-role", 404);
  passed("file_acl_matrix");

  // Listing uses the same ACL: each actor sees only the files they can read.
  assert.deepEqual(await fileIds("guest", "acl-files"), ["file-any"]);
  assert.deepEqual(await fileIds("bob", "acl-files"), ["file-any", "file-bob", "file-users"]);
  assert.deepEqual(await fileIds("dave", "acl-files"), [
    "file-any",
    "file-team",
    "file-team-edit",
    "file-users",
  ]);
  assert.deepEqual(await fileIds("alice", "acl-files"), [
    "file-any",
    "file-team",
    "file-team-edit",
    "file-team-role",
    "file-user",
    "file-users",
  ]);
  passed("file_list_matrix");

  await expect("bob", "PUT", "/storage/buckets/acl-files/files/file-team-edit", 401, {
    json: { name: "stolen.txt" },
  });
  await expect("bob", "DELETE", "/storage/buckets/acl-files/files/file-team-edit", 401);
  await expect("alice", "PUT", "/storage/buckets/acl-files/files/file-team-edit", 200, {
    json: { name: "renamed.txt" },
  });
  await expect("alice", "DELETE", "/storage/buckets/acl-files/files/file-team-edit", 204);
  await expect("guest", "PUT", "/storage/buckets/acl-files/files/file-any", 200, {
    json: { name: "guest-renamed.txt" },
  });
  await expect("guest", "DELETE", "/storage/buckets/acl-files/files/file-any", 204);
  passed("file_mutation_acl_matrix");

  // Wrong and cross-project credentials are rejected before any ACL applies,
  // even for a bucket whose permissions would let a guest read.
  const crossKey = await expect("otherProjectKey", "GET", "/storage/buckets/acl-files/files/file-users", 401);
  assert.equal(JSON.parse(crossKey.body.toString()).type, "user_unauthorized");
  await expect("wrongKey", "GET", "/storage/buckets/acl-files/files/file-users", 401);
  await expect("aliceExpired", "GET", "/storage/buckets/acl-users/files/users-file", 401);
  await expect("otherSession", "GET", "/storage/buckets/acl-users/files/users-file", 401);
  await expect("malformedSession", "GET", "/storage/buckets/acl-users/files/users-file", 401);
  await expect("otherProjectKey", "GET", "/storage/buckets/acl-users/files/users-file", 401);
  passed("wrong_credential_and_cross_project_denied");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-acl-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}