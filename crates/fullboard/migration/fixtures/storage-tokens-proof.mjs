// Usage: node crates/fullboard/migration/fixtures/storage-tokens-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node storage-tokens-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "storage-tokens";
const otherProject = "storage-tokens-other";
const key = "standard_synthetic_storage_tokens_key";
const readKey = "standard_synthetic_storage_tokens_read";
const writeKey = "standard_synthetic_storage_tokens_write";
const filesKey = "standard_synthetic_storage_tokens_files";
const otherKey = "standard_synthetic_storage_tokens_other";
const currentKey = "synthetic-storage-tokens-current";
const previousKey = "synthetic-storage-tokens-previous";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-tokens-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "storage-tokens-events" },
    queueConsumers: { "storage-tokens-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_CURRENT: "2",
      _APP_OPENSSL_KEY_OLDEST: "1",
      _APP_OPENSSL_KEY_V1: previousKey,
      _APP_OPENSSL_KEY_V2: currentKey,
    },
  }),
);

let db;

const digest = (value) => createHash("sha256").update(value).digest("hex");

const actors = {
  admin: { "x-appwrite-key": key },
  read: { "x-appwrite-key": readKey },
  write: { "x-appwrite-key": writeKey },
  files: { "x-appwrite-key": filesKey },
  otherProject: { "x-appwrite-key": otherKey },
  guest: {},
};

async function raw(actor, method, path, { body, contentType, json, headers = {}, targetProject = project } = {}) {
  const merged = { "x-appwrite-project": targetProject, ...headers, ...actors[actor] };
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    merged["content-type"] = contentType;
  }
  return runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: merged, body });
}

async function expect(actor, method, path, status, options = {}) {
  const response = await raw(actor, method, path, options);
  const body = Buffer.from(await response.arrayBuffer());
  if (response.status !== status) {
    throw new Error(
      `${actor} ${method} ${path}: expected ${status}, got ${response.status}: ${body.toString()}`,
    );
  }
  return { response, body };
}

async function jsonRequest(actor, method, path, { status = 200, ...options } = {}) {
  const { body } = await expect(actor, method, path, status, options);
  return body.length ? JSON.parse(body.toString()) : null;
}

async function denied(actor, method, path, status, type, options = {}) {
  const { body } = await expect(actor, method, path, status, options);
  const payload = JSON.parse(body.toString());
  assert.equal(payload.code, status, `${method} ${path} code`);
  assert.equal(payload.type, type, `${method} ${path} type`);
  return payload;
}

function permission(action, role) {
  return `${action}("${role}")`;
}

let uploadSequence = 0;
function multipartBody(filename, bytes, fields) {
  uploadSequence += 1;
  const boundary = "fullboard-storage-tokens-" + uploadSequence;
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

async function upload(actor, bucket, filename, bytes, { fileId, targetProject = project } = {}) {
  uploadSequence += 1;
  fileId ??= "token-file-" + uploadSequence;
  const { body, contentType } = multipartBody(filename, bytes, { fileId });
  const response = await raw(actor, "POST", `/storage/buckets/${bucket}/files`, {
    body,
    contentType,
    targetProject,
  });
  const text = Buffer.from(await response.arrayBuffer()).toString();
  assert.equal(response.status, 201, `upload ${fileId}: ${text}`);
  return fileId;
}

async function createBucket(actor, bucketId, { targetProject = project, permissions = [] } = {}) {
  return jsonRequest(actor, "POST", "/storage/buckets", {
    targetProject,
    status: 201,
    json: {
      bucketId,
      name: "Token proof " + bucketId,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions,
    },
  });
}

const base64url = (value) => Buffer.from(value).toString("base64url");

function signJwt(claims, secret) {
  const message = `${base64url(JSON.stringify({ alg: "HS256", typ: "JWT" }))}.${base64url(JSON.stringify(claims))}`;
  return `${message}.${createHmac("sha256", secret).update(message).digest("base64url")}`;
}

function verifyJwt(token, secret) {
  const [header, payload, tag] = token.split(".");
  const expected = createHmac("sha256", secret).update(`${header}.${payload}`).digest("base64url");
  return expected === tag;
}

function claimsOf(token) {
  const [, payload] = token.split(".");
  return JSON.parse(Buffer.from(payload, "base64url").toString());
}

function createToken(actor, bucket, file, { status = 201, json, targetProject = project } = {}) {
  return jsonRequest(actor, "POST", `/tokens/buckets/${bucket}/files/${file}`, {
    status,
    targetProject,
    ...(json === undefined ? {} : { json }),
  });
}

function useToken(token, bucket, file, { actor = "guest", action = "download", headers, targetProject = project } = {}) {
  return raw(actor, "GET", `/storage/buckets/${bucket}/files/${file}/${action}?token=${encodeURIComponent(token)}`, {
    headers,
    targetProject,
  });
}

async function tokenRow(tokenId, targetProject = project) {
  return db
    .prepare(
      "SELECT project_id,id,bucket_id,file_id,object_key,resource_internal_id,issued_at,expires_at_ms," +
        "accessed_at_ms,legacy,revision,response FROM platform_file_tokens WHERE project_id=?1 AND id=?2",
    )
    .bind(targetProject, tokenId)
    .first();
}

const payloadA = Buffer.from("storage token proof payload A\n".repeat(4));
const payloadB = Buffer.from("storage token proof payload B\n".repeat(4));
const payloadC = Buffer.from("storage token proof payload C\n".repeat(4));
const payloadOther = Buffer.from("storage token proof payload other\n".repeat(4));
const now = Date.now();

try {
  db = await runtime.getD1Database("PLATFORM");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(otherProject),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?1,?2,?3)")
      .bind(
        project,
        digest(key),
        JSON.stringify([
          "tokens.read",
          "tokens.write",
          "files.read",
          "files.write",
          "buckets.read",
          "buckets.write",
        ]),
      ),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?1,?2,?3)")
      .bind(project, digest(readKey), JSON.stringify(["tokens.read"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?1,?2,?3)")
      .bind(project, digest(writeKey), JSON.stringify(["tokens.write"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?1,?2,?3)")
      .bind(project, digest(filesKey), JSON.stringify(["files.read", "buckets.read"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?1,?2,?3)")
      .bind(
        otherProject,
        digest(otherKey),
        JSON.stringify([
          "tokens.read",
          "tokens.write",
          "files.read",
          "files.write",
          "buckets.read",
          "buckets.write",
        ]),
      ),
  ]);

  await createBucket("admin", "tokens-private");
  await createBucket("admin", "tokens-second");
  await createBucket("otherProject", "other-bucket", { targetProject: otherProject });
  const fileA = await upload("admin", "tokens-private", "a.txt", payloadA, { fileId: "token-a" });
  const fileB = await upload("admin", "tokens-private", "b.txt", payloadB, { fileId: "token-b" });
  const fileC = await upload("admin", "tokens-second", "c.txt", payloadC, { fileId: "token-c" });
  const fileOther = await upload("otherProject", "other-bucket", "other.txt", payloadOther, {
    fileId: "other-file",
    targetProject: otherProject,
  });

  // A private bucket: without a token a guest gets 401, so every success below
  // is granted by the token and every refusal is a real denial.
  await denied("guest", "GET", `/storage/buckets/tokens-private/files/${fileA}/download`, 401, "user_unauthorized");
  await denied("guest", "GET", `/storage/buckets/tokens-private/files/${fileA}`, 401, "user_unauthorized");

  // Create, read, list, update and revoke, plus the model and storage shape.
  const created = await createToken("admin", "tokens-private", fileA);
  assert.deepEqual(Object.keys(created).sort(), [
    "$createdAt",
    "$id",
    "accessedAt",
    "expire",
    "resourceId",
    "resourceType",
    "secret",
  ]);
  assert.equal(created.resourceId, `tokens-private:${fileA}`);
  assert.equal(created.resourceType, "files");
  // ResourceToken::expire is required with an empty default and Document::isSet()
  // treats null as unset, so the reference answers "" for a token without expiry.
  assert.equal(created.expire, "");
  assert.equal(created.accessedAt, "", "the resource-token model defaults accessedAt to an empty string");
  assert.equal(typeof created.secret, "string");
  assert.ok(created.secret.split(".").length === 3, "the token secret is a JWT");

  const claims = claimsOf(created.secret);
  assert.equal(claims.tokenId, created.$id);
  assert.equal(claims.resourceId, `tokens-private:${fileA}`);
  assert.equal(claims.resourceType, "files");
  assert.equal(claims.project, project);
  assert.ok(claims.resourceInternalId.startsWith("native:"), "native tokens carry a native internal id");
  assert.equal(claims.iat, Math.floor(Date.parse(created.$createdAt) / 1000));
  assert.ok(!("exp" in claims), "a token without expiry has no exp claim");
  assert.ok(verifyJwt(created.secret, currentKey), "the secret is signed with the current key version");
  assert.ok(!verifyJwt(created.secret, previousKey), "the secret is not signed with the previous key");

  const storedCreate = await tokenRow(created.$id);
  assert.equal(storedCreate.legacy, 0);
  assert.equal(storedCreate.bucket_id, "tokens-private");
  assert.equal(storedCreate.file_id, fileA);
  assert.equal(storedCreate.expires_at_ms, null);
  assert.ok(storedCreate.object_key, "the token is bound to the stored object");
  assert.equal(storedCreate.issued_at, claims.iat);
  const storedModel = JSON.parse(storedCreate.response);
  assert.ok(!("secret" in storedModel), "the stored model holds no secret");
  assert.ok(!("resourceInternalId" in storedModel), "the stored model holds no internal resource id");
  assert.equal(storedModel.accessedAt, "", "the stored model keeps the empty accessedAt default");
  assert.deepEqual(Object.keys(storedModel).sort(), [
    "$createdAt",
    "$id",
    "$updatedAt",
    "accessedAt",
    "expire",
    "resourceId",
    "resourceType",
  ]);

  const fetched = await jsonRequest("admin", "GET", `/tokens/${created.$id}`);
  assert.equal(fetched.$id, created.$id);
  assert.equal(fetched.secret, created.secret, "reads re-derive the same signed secret");
  assert.ok(!("resourceInternalId" in fetched), "a read does not expose the internal resource id");
  assert.equal(fetched.accessedAt, "", "a read returns the empty accessedAt default");
  assert.ok(!("$updatedAt" in fetched), "a read matches the response model");

  const listed = await jsonRequest("admin", "GET", `/tokens/buckets/tokens-private/files/${fileA}`);
  assert.ok(listed.total >= 1, "the list counts the token");
  const listedToken = listed.tokens.find((token) => token.$id === created.$id);
  assert.ok(listedToken, "the list returns the token");
  assert.equal(listedToken.secret, created.secret);
  assert.equal(listedToken.resourceId, `tokens-private:${fileA}`);
  assert.equal(listedToken.accessedAt, "", "a list returns the empty accessedAt default");
  assert.ok(!("resourceInternalId" in listedToken));

  const expire = new Date(Date.now() + 3_600_000).toISOString();
  const updated = await jsonRequest("admin", "PATCH", `/tokens/${created.$id}`, { json: { expire } });
  assert.equal(Date.parse(updated.expire), Date.parse(expire));
  const claimsWithExp = claimsOf(updated.secret);
  assert.equal(claimsWithExp.exp, Math.floor(Date.parse(expire) / 1000));
  const storedUpdated = await tokenRow(created.$id);
  assert.equal(storedUpdated.expires_at_ms, Date.parse(expire));
  assert.equal(JSON.parse(storedUpdated.response).expire, updated.expire);
  assert.ok(storedUpdated.revision >= 1, "the update bumps the revision for its event");

  const limited = await jsonRequest(
    "admin",
    "GET",
    `/tokens/buckets/tokens-private/files/${fileA}?` +
      new URLSearchParams({ 'queries[]': JSON.stringify({ method: "limit", values: [1] }) }),
  );
  assert.equal(limited.tokens.length, 1);
  assert.equal(limited.total, 1);

  const filtered = await jsonRequest(
    "admin",
    "GET",
    `/tokens/buckets/tokens-private/files/${fileA}?` +
      new URLSearchParams({
        'queries[]': JSON.stringify({ method: "equal", attribute: "expire", values: [updated.expire] }),
      }),
  );
  assert.equal(filtered.total, 1);
  assert.equal(filtered.tokens[0].$id, created.$id);

  const cleared = await jsonRequest("admin", "PATCH", `/tokens/${created.$id}`, { json: { expire: null } });
  assert.equal(cleared.expire, "");
  assert.ok(!("exp" in claimsOf(cleared.secret)), "clearing the expiry removes exp from the JWT");
  assert.equal((await tokenRow(created.$id)).expires_at_ms, null);

  const clearedByDefault = await jsonRequest("admin", "PATCH", `/tokens/${created.$id}`, { json: {} });
  assert.equal(clearedByDefault.expire, "");

  // The token is the only credential: download, range view and preview all pass,
  // and the access timestamp is written once.
  const downloaded = await expect(
    "guest",
    "GET",
    `/storage/buckets/tokens-private/files/${fileA}/download?token=${encodeURIComponent(created.secret)}`,
    200,
  );
  assert.ok(downloaded.body.equals(payloadA), "the token downloads the exact object");
  assert.match(downloaded.response.headers.get("content-disposition") ?? "", /attachment/);

  const ranged = await expect(
    "guest",
    "GET",
    `/storage/buckets/tokens-private/files/${fileA}/view?token=${encodeURIComponent(created.secret)}`,
    206,
    { headers: { range: "bytes=0-9" } },
  );
  assert.ok(ranged.body.equals(payloadA.subarray(0, 10)), "the token serves a range of the object");

  const previewed = await expect(
    "guest",
    "GET",
    `/storage/buckets/tokens-private/files/${fileA}/preview?token=${encodeURIComponent(created.secret)}`,
    200,
  );
  assert.equal(previewed.response.headers.get("content-type"), "image/png");

  const accessed = await tokenRow(created.$id);
  assert.ok(accessed.accessed_at_ms >= now, "the first access records accessedAt");
  assert.ok(JSON.parse(accessed.response).accessedAt, "the stored model carries accessedAt");
  await useToken(created.secret, "tokens-private", fileA);
  assert.equal((await tokenRow(created.$id)).accessed_at_ms, accessed.accessed_at_ms, "re-access is throttled");
  passed("create_read_list_update_access");

  // Wrong file, wrong bucket, wrong project and a foreign token are all refused.
  const wrongFile = await useToken(created.secret, "tokens-private", fileB);
  assert.equal(wrongFile.status, 401, "a token for another file is refused");
  assert.equal(JSON.parse(await wrongFile.text()).type, "user_unauthorized");
  const wrongBucket = await useToken(created.secret, "tokens-second", fileC);
  assert.equal(wrongBucket.status, 401, "a token for another bucket is refused");
  assert.equal(JSON.parse(await wrongBucket.text()).type, "user_unauthorized");

  const foreign = await jsonRequest("otherProject", "GET", `/tokens/${created.$id}`, {
    status: 404,
    targetProject: otherProject,
  });
  assert.equal(foreign.type, "token_not_found");
  await denied(
    "otherProject",
    "POST",
    `/tokens/buckets/tokens-private/files/${fileA}`,
    404,
    "storage_bucket_not_found",
    { targetProject: otherProject },
  );

  const otherToken = await createToken("otherProject", "other-bucket", fileOther, { targetProject: otherProject });
  const otherDownload = await expect(
    "guest",
    "GET",
    `/storage/buckets/other-bucket/files/${fileOther}/download?token=${encodeURIComponent(otherToken.secret)}`,
    200,
    { targetProject: otherProject },
  );
  assert.ok(otherDownload.body.equals(payloadOther));
  const crossProjectToken = await useToken(otherToken.secret, "tokens-private", fileA);
  assert.equal(crossProjectToken.status, 401, "a token from another project is refused");
  const crossProjectGuest = await useToken(created.secret, "other-bucket", fileOther, { targetProject: otherProject });
  assert.equal(crossProjectGuest.status, 401, "a token presented to another project is refused");
  const invalid = await useToken("invalid", "tokens-private", fileA);
  assert.equal(invalid.status, 401, "an unparseable token falls back to the ACL, which denies");
  passed("wrong_file_bucket_project_denied");

  // Scope separation and project isolation on the token routes themselves.
  await denied("read", "POST", `/tokens/buckets/tokens-private/files/${fileA}`, 401, "general_unauthorized_scope");
  await denied("read", "PATCH", `/tokens/${created.$id}`, 401, "general_unauthorized_scope", {
    json: { expire: null },
  });
  await denied("read", "DELETE", `/tokens/${created.$id}`, 401, "general_unauthorized_scope");
  assert.equal((await jsonRequest("read", "GET", `/tokens/${created.$id}`)).$id, created.$id);
  await denied("write", "GET", `/tokens/${created.$id}`, 401, "general_unauthorized_scope");
  await denied("write", "GET", `/tokens/buckets/tokens-private/files/${fileA}`, 401, "general_unauthorized_scope");
  await denied("files", "GET", `/tokens/${created.$id}`, 401, "general_unauthorized_scope");
  await denied("files", "POST", `/tokens/buckets/tokens-private/files/${fileA}`, 401, "general_unauthorized_scope");
  const writeToken = await createToken("write", "tokens-private", fileA);
  await expect("write", "DELETE", `/tokens/${writeToken.$id}`, 204);
  passed("scope_and_project_isolation");

  // Expiry: create a short-lived token, use it, then wait for its own clock.
  const shortExpire = new Date(Date.now() + 1_500).toISOString();
  const short = await createToken("admin", "tokens-private", fileB, { json: { expire: shortExpire } });
  const before = await useToken(short.secret, "tokens-private", fileB);
  assert.equal(before.status, 200, "the short-lived token works before expiry");
  const deadline = Date.parse(shortExpire) + 100;
  while (Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  const after = await useToken(short.secret, "tokens-private", fileB);
  assert.equal(after.status, 401, "an expired token no longer grants file access");
  assert.equal((await jsonRequest("admin", "GET", `/tokens/${short.$id}`)).$id, short.$id, "an expired token is still readable until the sweep");

  // D1-side expiry: a token whose row expired is refused even with a live JWT.
  const older = new Date(Date.now() - 60_000).toISOString();
  await db
    .prepare("UPDATE platform_file_tokens SET expires_at_ms=?, response=json_set(response,'$.expire',?) WHERE project_id=? AND id=?")
    .bind(Date.parse(older), older, project, short.$id)
    .run();
  const revoked = await useToken(short.secret, "tokens-private", fileB);
  assert.equal(revoked.status, 401, "the database expiry is enforced against a live JWT");
  passed("expiry_enforced");

  // Revocation: the deleted row makes the JWT replay and every read fail.
  const doomed = await createToken("admin", "tokens-second", fileC);
  assert.equal((await useToken(doomed.secret, "tokens-second", fileC)).status, 200);
  await expect("admin", "DELETE", `/tokens/${doomed.$id}`, 204);
  assert.equal(await tokenRow(doomed.$id), null, "revocation deletes the row");
  const replay = await useToken(doomed.secret, "tokens-second", fileC);
  assert.equal(replay.status, 401, "a revoked token cannot be replayed");
  await denied("admin", "GET", `/tokens/${doomed.$id}`, 404, "token_not_found");
  await denied("admin", "DELETE", `/tokens/${doomed.$id}`, 404, "token_not_found");
  await denied("admin", "PATCH", `/tokens/${doomed.$id}`, 404, "token_not_found", { json: { expire: null } });
  passed("revocation_refuses_replay");

  // A PHP-shaped legacy row (no project claim) verifies with the old key version.
  const legacyId = "legacy-token-1";
  const legacyIssued = Math.floor(Date.now() / 1000) - 60;
  const legacyModel = JSON.stringify({
    $id: legacyId,
    $createdAt: new Date(legacyIssued * 1000).toISOString(),
    $updatedAt: new Date(legacyIssued * 1000).toISOString(),
    resourceId: `tokens-private:${fileB}`,
    resourceType: "files",
    expire: null,
    accessedAt: null,
  });
  await db
    .prepare(
      "INSERT INTO platform_file_tokens(project_id,id,bucket_id,file_id,object_key,resource_internal_id," +
        "issued_at,expires_at_ms,legacy,response) VALUES(?1,?2,?3,?4,?5,?6,?7,NULL,1,?8)",
    )
    .bind(
      project,
      legacyId,
      "tokens-private",
      fileB,
      (await tokenRow(short.$id)).object_key,
      "7:9",
      legacyIssued,
      legacyModel,
    )
    .run();
  const legacyClaims = {
    tokenId: legacyId,
    resourceId: `tokens-private:${fileB}`,
    resourceType: "files",
    resourceInternalId: "7:9",
    iat: legacyIssued,
  };
  const legacyJwt = signJwt(legacyClaims, previousKey);
  const legacyUse = await useToken(legacyJwt, "tokens-private", fileB);
  assert.equal(legacyUse.status, 200, "a legacy token signed with the old key still works");

  const tampered = legacyJwt.slice(0, -2) + (legacyJwt.endsWith("A") ? "BB" : "AA");
  assert.equal((await useToken(tampered, "tokens-private", fileB)).status, 401, "a tampered signature is refused");
  const wrongInternal = await useToken(signJwt({ ...legacyClaims, resourceInternalId: "7:8" }, previousKey), "tokens-private", fileB);
  assert.equal(wrongInternal.status, 401, "a claim that does not match the row is refused");
  const expiredJwt = await useToken(
    signJwt({ ...legacyClaims, iat: legacyIssued - 400 * 24 * 3600, exp: legacyIssued - 3600 }, previousKey),
    "tokens-private",
    fileB,
  );
  assert.equal(expiredJwt.status, 401, "an expired JWT is refused");
  passed("legacy_and_signature_verification");

  // Validation and error shapes.
  const past = await denied(
    "admin",
    "POST",
    `/tokens/buckets/tokens-private/files/${fileA}`,
    400,
    "general_argument_invalid",
    { json: { expire: "2020-01-01T00:00:00.000Z" } },
  );
  assert.equal(
    past.message,
    "Invalid `expire` param: Value must be valid date in the future and between 0000-01-01 00:00:00 and 9999-12-31 00:00:00. or null",
  );
  await denied("admin", "PATCH", `/tokens/${created.$id}`, 400, "general_argument_invalid", {
    json: { expire: "2020-01-01T00:00:00.000Z" },
  });
  await denied("admin", "POST", `/tokens/buckets/tokens-private/files/${fileA}`, 400, "general_argument_invalid", {
    json: { expire: 123 },
  });
  await denied("admin", "PATCH", `/tokens/${created.$id}`, 400, "general_argument_invalid", {
    json: { expire: [] },
  });
  await denied("admin", "POST", "/tokens/buckets/tokens-missing/files/token-a", 404, "storage_bucket_not_found");
  await denied("admin", "POST", "/tokens/buckets/tokens-private/files/token-missing", 404, "storage_file_not_found");
  await denied("admin", "GET", "/tokens/token-missing", 404, "token_not_found");
  await denied("admin", "POST", "/tokens/buckets/bad%21id/files/token-a", 400, "general_argument_invalid");
  await denied("admin", "GET", "/tokens/bad%21id", 400, "general_argument_invalid");
  const createHeaders = await expect("admin", "POST", `/tokens/buckets/tokens-private/files/${fileA}`, 201);
  assert.match(createHeaders.response.headers.get("cache-control") ?? "", /no-store/);
  assert.equal(createHeaders.response.headers.get("content-type"), "application/json; charset=UTF-8");
  passed("validation_and_error_shapes");

  // The secret only exists in the response: never in D1, events or a read model.
  const rows = await db
    .prepare("SELECT id,response FROM platform_file_tokens WHERE project_id=?1")
    .bind(project)
    .all();
  for (const row of rows.results) {
    assert.ok(!("secret" in JSON.parse(row.response)), `row ${row.id} stores no secret`);
  }
  const events = await db
    .prepare("SELECT event,payload FROM platform_outbox WHERE project_id=?1 AND event LIKE 'tokens.%'")
    .bind(project)
    .all();
  assert.ok(events.results.length >= 3, "token mutations publish events");
  for (const event of events.results) {
    assert.ok(!event.payload.includes('"secret"'), `${event.event} excludes the JWT`);
    assert.ok(!event.payload.includes("resourceInternalId"), `${event.event} excludes the internal id`);
  }
  passed("secret_never_persisted");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-tokens-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}