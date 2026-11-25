// Adversarial storage / S3 proof: the abuse cases around buckets, files, tokens,
// presigned URLs, SigV4, encryption envelopes, multipart and the storage
// collector. Every scenario drives the real Worker through Miniflare and
// asserts the exact status and error document; nothing here re-implements a
// control the Worker is supposed to own.
//
// Run: node crates/fullboard/migration/fixtures/adversarial-storage-proof.mjs <worker bundle directory> <local D1 persistence directory>
//
// Prerequisites: index.js + index_bg.wasm from worker-build for
// crates/fullboard/worker, and a local D1/R2 persistence directory with every
// crates/fullboard/worker/migrations/*.sql applied (run-local-campaign.sh does
// both). The suite owns the persistence directory it is given: it clears its
// own projects' buckets, files, tokens, webhooks and the shared cleanup ledger
// before seeding, so reruns start from the same state.
//
// Matrix (scenario id -> control):
//   key_traversal_storage         `..`, `.`, empty and encoded folder/name
//                                 segments never become an R2 object key
//   key_traversal_s3              S3 logical keys reject empty/`.`/`..` folders
//                                 and absolute or foreign copy sources
//   key_encoding                  percent-encoded and UTF-8 copy sources resolve
//                                 to the same logical key, never a path
//   mime_allowlist_storage        extension allowlist + content signature
//   mime_sniffing_storage         the stored type comes from the bytes
//   svg_sanitizer_storage         script/event/external references stripped,
//                                 DTD/entity declarations and attr bombs refused
//   mime_allowlist_s3             same policy behind SigV4, including copy
//   svg_sanitizer_s3              sanitizer runs on the S3 write path
//   response_hardening_s3         attachment + nosniff + CSP for active types
//   oversized_storage             declared >20 MB answered before the body
//   chunk_range_storage           alignment, count cap, duplicate-chunk conflict
//   oversized_s3                  declared body refused before buffering
//   payload_binding_s3            body substitution fails the signed hash
//   aws_chunked_s3                malformed framing refused, valid framing stored
//   range_s3                      multi/backwards/zero ranges, clamping, 304/412
//   range_storage                 multi/zero ranges, clamping, ACL before range
//   signed_push_urls              push JWT expiry/scope/binding tampering
//   file_tokens                   token expiry, revocation, file-bucket binding,
//                                 scope denial, secret never stored in clear
//   sigv4_rules                   skew, presigned expiry, duplicate params,
//                                 scope, method/path substitution
//   cross_project                 bucket/file/copy/multipart isolation
//   encryption_envelope           ciphertext, AAD segment swap, key/version swap
//   multipart_s3                  part substitution, completion ETag and upload
//                                 id hijack, bucket replacement fence
//   gc_fences                     live rows and deadlines protect R2 objects
//   ssrf_remote_fetches           private/loopback/link-local/userinfo URLs
//                                 refused for avatars and webhooks
//   secret_leaks                  no key, token, envelope or foreign byte in a
//                                 response, error body or stored model
//
// Documented residuals this proof pins as *hardened responses*, not as content
// policy: the S3 gateway trusts a client Content-Type for unrestricted buckets
// (docs/upload-security.md F-02), and a presigned URL is a bearer capability
// until X-Amz-Expires (docs/threat-model.md R22). Both are asserted only where
// the Worker itself contains the response.
import assert from "node:assert/strict";
import net from "node:net";
import { createCipheriv, createHash, createHmac, randomBytes } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node adversarial-storage-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const bundleEntry = resolve(bundle, "index.js");

const project = "storage-adversarial";
const other = "storage-adversarial-other";
const adminSecret = "standard_synthetic_storage_adversarial_key";
const readerSecret = "standard_synthetic_storage_adversarial_read";
const tokenWriteSecret = "standard_synthetic_storage_adversarial_tokens";
const s3ReaderSecret = "standard_synthetic_storage_adversarial_s3read";
const otherSecret = "standard_synthetic_storage_adversarial_other";
const instanceKey = "synthetic-storage-adversarial-key";
const marker = "ADVERSARIAL-PLAINTEXT-MARKER-7f3c";
const foreignMarker = "FOREIGN-PROJECT-SECRET-MARKER-91bd";
const folderMessage =
  "Folder must be `/`-separated segments without empty, `.`, or `..` segments, must not start with `/`, " +
  "must not contain control characters, and must be at most 2048 characters long including the trailing slash.";
const sizeMessage =
  "The file size is either not valid or exceeds the maximum allowed size. Please check the file or the value " +
  "of the _APP_STORAGE_LIMIT environment variable.";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "adversarial-storage-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "storage-adversarial-events" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: instanceKey,
    },
  }),
);

let host = "127.0.0.1";
let db;
let r2;
let privateTokenSecret = "";

// ---------------------------------------------------------------------------
// Crypto and AWS Signature V4 helpers
// ---------------------------------------------------------------------------

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function md5(value) {
  return createHash("md5").update(value).digest("hex");
}

function amzDate(offsetSeconds = 0) {
  return new Date(Date.now() + offsetSeconds * 1000)
    .toISOString()
    .replace(/[:-]|\.\d{3}/g, "");
}

function awsEncode(value) {
  return encodeURIComponent(value).replace(/[!'()*]/g, (character) =>
    "%" + character.charCodeAt(0).toString(16).toUpperCase(),
  );
}

function canonicalQuery(pairs) {
  return pairs
    .map(([name, value]) => [awsEncode(name), awsEncode(value)])
    .sort(([leftKey, leftValue], [rightKey, rightValue]) =>
      leftKey === rightKey ? (leftValue < rightValue ? -1 : 1) : leftKey < rightKey ? -1 : 1,
    )
    .map(([name, value]) => name + "=" + value)
    .join("&");
}

function queryString(pairs) {
  return pairs.map(([name, value]) => `${awsEncode(name)}=${awsEncode(value)}`).join("&");
}

function signingKey(secret, date) {
  let signing = "AWS4" + secret;
  for (const segment of [date, "us-east-1", "s3", "aws4_request"]) {
    signing = createHmac("sha256", signing).update(segment).digest();
  }
  return signing;
}

function signature(stringToSign, secret, date) {
  return createHmac("sha256", signingKey(secret, date.slice(0, 8))).update(stringToSign).digest("hex");
}

function collapse(value) {
  return String(value).trim().replace(/\s+/g, " ");
}

function canonicalRequest({ method, path, query, headers, payloadHash, signedHeaders }) {
  const names = signedHeaders.slice().sort();
  const lines = names.map((name) => `${name}:${collapse(headers[name] ?? "")}\n`).join("");
  return [method, path, canonicalQuery(query), lines, names.join(";"), payloadHash].join("\n");
}

function sign({ method, path, query, headers, payloadHash, date, key, access }) {
  const signedHeaders = Object.keys(headers);
  const scope = `${date.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const request = canonicalRequest({ method, path, query, headers, payloadHash, signedHeaders: signedHeaders.slice().sort() });
  const stringToSign = `AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha256(request)}`;
  return (
    `AWS4-HMAC-SHA256 Credential=${access}/${scope}, ` +
    `SignedHeaders=${signedHeaders.slice().sort().join(";")}, Signature=${signature(stringToSign, key, date)}`
  );
}

async function signed({
  method,
  path,
  query = [],
  extraQuery = [],
  body = Buffer.alloc(0),
  headers = {},
  unsigned = {},
  signedHeaders,
  payloadHash: payloadOverride,
  key = adminSecret,
  access = project,
  date = amzDate(),
  status = 200,
}) {
  const payloadHash = payloadOverride ?? sha256(body);
  const amz = { host, "x-amz-content-sha256": payloadHash, "x-amz-date": date };
  for (const [name, value] of Object.entries(headers)) {
    if (name.toLowerCase().startsWith("x-amz-")) {
      amz[name.toLowerCase()] = value;
    }
  }
  const authorization = sign({
    method,
    path,
    query,
    headers: signedHeaders ? Object.fromEntries(signedHeaders.map((name) => [name, amz[name] ?? host])) : amz,
    payloadHash,
    date,
    key,
    access,
  });
  const dispatched = query.concat(extraQuery);
  const url = `http://${host}${path}${dispatched.length ? "?" + queryString(dispatched) : ""}`;
  const response = await runtime.dispatchFetch(url, {
    method,
    headers: {
      "accept-encoding": "identity",
      ...headers,
      ...unsigned,
      "x-amz-content-sha256": payloadHash,
      "x-amz-date": date,
      authorization,
    },
    body: method === "PUT" || method === "POST" ? body : undefined,
  });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text.slice(0, 500)}`);
  }
  return {
    status: response.status,
    headers: response.headers,
    text,
    xml: text.startsWith("<?xml") ? text : null,
  };
}

/**
 * A presigned URL. `extra` parameters are signed too, so callers can bind a
 * response override the way an SDK does.
 */
function presigned(method, path, { expires = 60, date = amzDate(), key = adminSecret, access = project, extra = [] } = {}) {
  const scope = `${date.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const query = [
    ["X-Amz-Algorithm", "AWS4-HMAC-SHA256"],
    ["X-Amz-Credential", `${access}/${scope}`],
    ["X-Amz-Date", date],
    ["X-Amz-Expires", String(expires)],
    ["X-Amz-SignedHeaders", "host"],
    ...extra,
  ];
  const canonical = canonicalQuery(query);
  const request = [method, path, canonical, `host:${host}\n`, "host", "UNSIGNED-PAYLOAD"].join("\n");
  const stringToSign = `AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha256(request)}`;
  return `${path}?${canonical}&X-Amz-Signature=${signature(stringToSign, key, date)}`;
}

async function s3Fetch(method, pathAndQuery, { headers = {}, body } = {}) {
  const response = await runtime.dispatchFetch(`http://${host}${pathAndQuery}`, {
    method,
    headers: { "accept-encoding": "identity", ...headers },
    body,
  });
  const text = await response.text();
  return { status: response.status, headers: response.headers, text, xml: text.startsWith("<?xml") ? text : null };
}

function xmlValue(document, tag) {
  if (!document) {
    return null;
  }
  const start = document.indexOf(`<${tag}>`);
  const end = document.indexOf(`</${tag}>`, start);
  return start < 0 || end < 0 ? null : document.slice(start + tag.length + 2, end);
}

function s3Error(result, status, code, message) {
  assert.equal(result.status, status, result.text.slice(0, 400));
  assert.equal(xmlValue(result.xml, "Code"), code, result.text.slice(0, 400));
  if (message !== undefined) {
    assert.equal(xmlValue(result.xml, "Message"), message, result.text.slice(0, 400));
  }
}

// ---------------------------------------------------------------------------
// Storage API helpers
// ---------------------------------------------------------------------------

async function storageJson(
  method,
  path,
  { body, contentType, json, headers = {}, apiKey = adminSecret, targetProject = project, status = 200 } = {},
) {
  const merged = { "x-appwrite-project": targetProject, "accept-encoding": "identity", ...headers };
  if (apiKey !== null) {
    merged["x-appwrite-key"] = apiKey;
  }
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    merged["content-type"] = contentType;
  }
  const response = await runtime.dispatchFetch(`http://${host}/v1${path}`, { method, headers: merged, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text.slice(0, 500)}`);
  }
  return {
    status: response.status,
    headers: response.headers,
    text,
    json: text.startsWith("{") ? JSON.parse(text) : null,
  };
}

async function storageBytes(method, path, { headers = {}, apiKey = adminSecret, status = 200 } = {}) {
  const merged = {
    "x-appwrite-project": project,
    "accept-encoding": "identity",
    ...(apiKey === null ? {} : { "x-appwrite-key": apiKey }),
    ...headers,
  };
  const response = await runtime.dispatchFetch(`http://${host}/v1${path}`, { method, headers: merged });
  const bytes = Buffer.from(await response.arrayBuffer());
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${bytes.toString().slice(0, 500)}`);
  }
  return { status: response.status, headers: response.headers, bytes };
}

function storageError(result, status, type, message) {
  assert.equal(result.status, status, result.text.slice(0, 400));
  assert.equal(result.json?.type, type);
  assert.equal(result.json?.code, status);
  if (message !== undefined) {
    assert.equal(result.json?.message, message);
  }
}

let uploadSequence = 0;
function multipart(filename, bytes, fields = {}) {
  uploadSequence += 1;
  const boundary = "fullboard-adversarial-" + uploadSequence;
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

async function upload(
  bucket,
  filename,
  bytes,
  { fileId, folder, status = 201, contentRange, targetProject = project } = {},
) {
  uploadSequence += 1;
  fileId ??= "adv-file-" + uploadSequence;
  const fields = { fileId };
  if (folder !== undefined) {
    fields.folder = folder;
  }
  const { body, contentType } = multipart(filename, bytes, fields);
  const headers = contentRange ? { "content-range": contentRange, "x-appwrite-id": fileId } : {};
  const result = await storageJson("POST", `/storage/buckets/${bucket}/files`, {
    body,
    contentType,
    headers,
    status,
    targetProject,
  });
  return { fileId, model: result.json };
}

async function createBucket(bucketId, { targetProject = project, ...policy } = {}) {
  return storageJson("POST", "/storage/buckets", {
    targetProject,
    status: 201,
    json: {
      bucketId,
      name: "Adversarial proof " + bucketId,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions: [],
      ...policy,
    },
  });
}

async function fileRow(bucket, id) {
  return db
    .prepare(
      "SELECT object_key, state, response FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, bucket, id)
    .first();
}

async function bucketRow(bucket, targetProject = project) {
  return db
    .prepare("SELECT generation, policy_revision, response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(targetProject, bucket)
    .first();
}

async function countFiles(bucket, targetProject = project) {
  const row = await db
    .prepare("SELECT count(*) AS total FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2")
    .bind(targetProject, bucket)
    .first();
  return row.total;
}

// The `utopia_auth::secrets::Sealed` envelope the S3 gateway opens.
function seal(projectId, id, value) {
  const derived = createHash("sha256")
    .update(Buffer.concat([Buffer.from("appwrite cloudflare auth storage v1\0"), Buffer.from(instanceKey)]))
    .digest();
  const associatedData = Buffer.from(JSON.stringify([projectId, "", "project-api-key", id]));
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", derived, nonce);
  cipher.setAAD(associatedData);
  const ciphertext = Buffer.concat([cipher.update(value, "utf8"), cipher.final(), cipher.getAuthTag()]);
  return JSON.stringify({
    version: 1,
    nonce: nonce.toString("base64"),
    data: ciphertext.toString("base64"),
  });
}

// ---------------------------------------------------------------------------
// JWT helpers (platform HS256, `_APP_OPENSSL_KEY_V1`)
// ---------------------------------------------------------------------------

const base64url = (value) => Buffer.from(value).toString("base64url");

function signJwt(claims, secret = instanceKey, header = { alg: "HS256", typ: "JWT" }) {
  const message = `${base64url(JSON.stringify(header))}.${base64url(JSON.stringify(claims))}`;
  return `${message}.${createHmac("sha256", secret).update(message).digest("base64url")}`;
}

function pushUrl({ projectId = project, bucketId, fileId, exp, iat, internal, secret = instanceKey, jwt }) {
  const token =
    jwt ??
    signJwt(
      {
        projectId,
        bucketId,
        fileId,
        ...(iat === undefined ? {} : { iat }),
        ...(exp === undefined ? {} : { exp }),
        ...(internal === undefined ? {} : { internal }),
      },
      secret,
    );
  return `/v1/storage/buckets/${bucketId}/files/${fileId}/push?project=${encodeURIComponent(projectId)}&jwt=${encodeURIComponent(token)}`;
}

function retimeJwt(token, patch) {
  const [header, payload, tag] = token.split(".");
  const claims = { ...JSON.parse(Buffer.from(payload, "base64url").toString()), ...patch };
  return `${header}.${base64url(JSON.stringify(claims))}.${tag}`;
}

// ---------------------------------------------------------------------------
// Raw socket request: proves a limit is enforced from the headers alone
// ---------------------------------------------------------------------------

function rawRequest({ method = "PUT", path, headers, bodyBytes = 1024, timeout = 5000 }) {
  return new Promise((resolvePromise, reject) => {
    const [hostname, port] = host.split(":");
    const socket = net.connect({ host: hostname, port: Number(port) }, () => {
      const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}`);
      socket.write(`${method} ${path} HTTP/1.1\r\n${lines.join("\r\n")}\r\n\r\n`);
      socket.write(Buffer.alloc(bodyBytes, 0x61));
    });
    let data = "";
    let timer;
    const finish = () => {
      clearTimeout(timer);
      socket.destroy();
      resolvePromise(data);
    };
    timer = setTimeout(finish, timeout);
    socket.on("data", (chunk) => {
      data += chunk.toString("latin1");
    });
    socket.on("error", (error) => {
      if (error.code === "EPIPE" || error.code === "ECONNRESET") {
        finish();
      } else {
        reject(error);
      }
    });
    socket.on("close", finish);
  });
}

function rawStatus(raw) {
  return Number(raw.split(" ")[1]);
}

// ---------------------------------------------------------------------------
// Leak checks
// ---------------------------------------------------------------------------

function assertNoLeak(body, label, values = []) {
  const text = Buffer.isBuffer(body) ? body.toString("latin1") : String(body);
  for (const value of [adminSecret, otherSecret, instanceKey, readerSecret, tokenWriteSecret, s3ReaderSecret]) {
    assert.ok(!text.includes(value), `${label}: leaked a project secret`);
  }
  for (const value of values.filter((value) => value)) {
    assert.ok(!text.includes(value), `${label}: leaked ${value.slice(0, 24)}`);
  }
}

const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
const hello = Buffer.from("hello adversarial storage\n");
const privateText = Buffer.from("private adversarial bytes\n");
const privateOther = Buffer.from("private other adversarial bytes\n");
const foreignText = Buffer.from(foreignMarker + "\n");
const unicodeText = Buffer.from("unicode-key survives exactly\n");
const plaintext = Buffer.from(
  Array.from({ length: 3 * 65536 + 96 }, (_, index) => marker.charCodeAt(index % marker.length)),
);

try {
  host = (await runtime.ready).host;
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");

  await db.batch([
    db.prepare("DELETE FROM platform_storage_files WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_storage_buckets WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_project_keys WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_file_tokens WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_webhooks WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_auth_attempts WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_outbox WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_storage_upload_gc"),
    db.prepare("DELETE FROM platform_s3_uploads"),
    db.prepare("DELETE FROM platform_storage_parts"),
    db.prepare("DELETE FROM platform_storage_gc"),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(other),
  ]);

  const adminScopes = JSON.stringify([
    "buckets.read",
    "buckets.write",
    "files.read",
    "files.write",
    "tokens.read",
    "tokens.write",
    "webhooks.read",
    "webhooks.write",
  ]);
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(project, "key-admin", sha256(adminSecret), adminScopes, seal(project, "key-admin", adminSecret)),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        project,
        "key-reader",
        sha256(readerSecret),
        JSON.stringify(["buckets.read", "files.read"]),
        seal(project, "key-reader", readerSecret),
      ),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        project,
        "key-tokens",
        sha256(tokenWriteSecret),
        JSON.stringify(["tokens.write"]),
        seal(project, "key-tokens", tokenWriteSecret),
      ),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        project,
        "key-s3-reader",
        sha256(s3ReaderSecret),
        JSON.stringify(["buckets.read", "files.read"]),
        seal(project, "key-s3-reader", s3ReaderSecret),
      ),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(other, "key-other", sha256(otherSecret), adminScopes, seal(other, "key-other", otherSecret)),
  ]);

  // Buckets and baseline objects. Each one isolates a single policy axis.
  await createBucket("adv-public");
  await createBucket("adv-type", { allowedFileExtensions: ["png"] });
  await createBucket("adv-media", { allowedFileExtensions: ["gif", "zip", "png"] });
  await createBucket("adv-private");
  await createBucket("adv-encrypted", { encryption: true });
  await createBucket("adv-gzip", { compression: "gzip" });
  await createBucket("adv-strip", { stripMetadata: true });
  await createBucket("adv-max", { maximumFileSize: 1024 });
  await createBucket("other-bucket", { targetProject: other });

  const helloFile = await upload("adv-public", "hello.txt", hello, { fileId: "hello-file", folder: "docs" });
  await upload("adv-public", "secret.txt", foreignText, { fileId: "public-secret" });
  await upload("adv-public", "évil.txt", unicodeText, { fileId: "unicode-file", folder: "dös sier" });
  await upload("adv-private", "private.txt", privateText, { fileId: "private-file" });
  await upload("adv-private", "private-other.txt", privateOther, { fileId: "private-other" });
  await upload("adv-type", "real.png", png, { fileId: "type-png" });
  await upload("other-bucket", "secret.txt", foreignText, { fileId: "other-secret", targetProject: other });
  await upload("adv-encrypted", "sealed.txt", plaintext, { fileId: "sealed-file" });
  await upload("adv-encrypted", "sealed-other.txt", privateOther, { fileId: "sealed-other" });

  assert.equal(helloFile.model.mimeType, "text/plain");
  assert.equal((await countFiles("adv-public")), 3);

  // S3 buckets are created through the gateway itself, including one whose
  // extension policy is then narrowed the way an operator would.
  await signed({ method: "PUT", path: "/v1/s3/s3-adv" });
  await signed({ method: "PUT", path: "/v1/s3/s3-type" });
  await signed({ method: "PUT", path: "/v1/s3/s3-multi" });
  await signed({ method: "PUT", path: "/v1/s3/s3-replaced" });
  const s3Bucket = await bucketRow("s3-adv");
  const s3Policy = JSON.parse(s3Bucket.response);
  assert.equal(s3Policy.encryption, false, "S3 cannot create an encrypting bucket");
  assert.equal(s3Policy.compression, "none");
  assert.equal(s3Policy.stripMetadata, false);
  assert.equal(s3Policy.antivirus, false);
  assert.equal(s3Policy.maximumFileSize, 30_000_000, "S3 uses the default storage limit");
  await db
    .prepare("UPDATE platform_storage_buckets SET response = json_set(response, '$.allowedFileExtensions', json(?3)) " +
      "WHERE project_id = ?1 AND id = ?2")
    .bind(project, "s3-type", JSON.stringify(["png"]))
    .run();

  const s3Hello = Buffer.from("hello from s3\n");
  await signed({ method: "PUT", path: "/v1/s3/s3-adv/docs/hello.txt", body: s3Hello, headers: { "content-type": "text/plain" } });
  await signed({ method: "PUT", path: "/v1/s3/s3-adv/docs/other.txt", body: Buffer.from("other object\n") });

  // -------------------------------------------------------------------------
  // 1. Logical keys never become R2 paths (Storage)
  // -------------------------------------------------------------------------
  for (const folder of ["../../etc", ".", "a//b", "/abs"]) {
    const form = multipart("x.txt", Buffer.from("x"), { fileId: "folder-" + uploadSequence, folder });
    const rejected = await storageJson("POST", "/storage/buckets/adv-public/files", {
      body: form.body,
      contentType: form.contentType,
      status: 400,
    });
    storageError(rejected, 400, "general_argument_invalid", "Invalid `folder` param.");
  }
  passed("key_traversal_storage_folders");

  const traversal = await upload("adv-public", "../../evil.txt", Buffer.from("traversal name\n"), {
    fileId: "traversal-name",
  });
  assert.ok(traversal.model.key.endsWith("evil.txt"), "the logical key keeps the display name");
  const traversalRow = await fileRow("adv-public", "traversal-name");
  assert.match(traversalRow.object_key, /^fullboard\/files\/[0-9a-f]{32}$/, "the R2 key is a random token");
  assert.notEqual(traversalRow.object_key, traversal.model.key, "the display key is not the object key");
  assert.equal(await r2.get(traversal.model.key), null, "no object exists at the display key");
  assert.equal(await r2.get("../../evil.txt"), null, "no object exists outside the storage layout");

  const encodedName = await upload("adv-public", "%2e%2e%2fevil-encoded.txt", Buffer.from("encoded\n"), {
    fileId: "traversal-encoded",
  });
  assert.equal(encodedName.model.name, "%2e%2e%2fevil-encoded.txt", "percent escapes stay literal in the name");
  const encodedRow = await fileRow("adv-public", "traversal-encoded");
  assert.match(encodedRow.object_key, /^fullboard\/files\/[0-9a-f]{32}$/);

  const listed = await r2.list({ prefix: "fullboard/files/" });
  for (const object of listed.objects) {
    assert.match(object.key, /^fullboard\/files\/[0-9a-f]{32}$/, "every storage object key is a token");
  }
  const unicodeRow = await fileRow("adv-public", "unicode-file");
  assert.equal(unicodeRow.object_key.startsWith("fullboard/files/"), true);
  assert.equal(JSON.parse(unicodeRow.response).name, "évil.txt", "UTF-8 names are preserved as data");
  passed("key_traversal_storage_names");

  const bidi = await upload("adv-public", "invoice\u202Egnp.exe", Buffer.from("bidi\n"), { fileId: "bidi-name" });
  const bidiDownload = await storageBytes("GET", "/storage/buckets/adv-public/files/bidi-name/download");
  const bidiDisposition = bidiDownload.headers.get("content-disposition");
  assert.equal(
    bidiDisposition,
    `attachment; filename="invoice_gnp.exe"; filename*=UTF-8''invoice%E2%80%AEgnp.exe`,
    "a right-to-left override is encoded, not emitted raw",
  );
  assert.ok(!bidiDisposition.includes("\u202E"), "the raw bidi control never reaches the header");
  assert.equal(bidi.model.name, "invoice\u202Egnp.exe");
  passed("key_filename_bidi_encoded");

  // -------------------------------------------------------------------------
  // 2. S3 logical keys reject traversal, absolute paths and foreign buckets
  // -------------------------------------------------------------------------
  const s3Traversal = [
    { path: "/v1/s3/s3-adv/a//b", method: "PUT", body: Buffer.from("x") },
    { path: "/v1/s3/s3-adv//etc/passwd", method: "PUT", body: Buffer.from("x") },
    { path: "/v1/s3/s3-adv/a//", method: "PUT", body: Buffer.from("x") },
    { path: "/v1/s3/s3-adv/a//b", method: "POST", query: [["uploads", ""]] },
  ];
  for (const request of s3Traversal) {
    const rejected = await signed({ ...request, status: 400 });
    s3Error(rejected, 400, "InvalidRequest", folderMessage);
  }
  const folderCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/copied-from-traversal.txt",
    headers: { "x-amz-copy-source": "s3-adv/../secret.txt" },
    status: 400,
  });
  s3Error(folderCopy, 400, "InvalidRequest", folderMessage);
  const foreignCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/copied-from-foreign.txt",
    headers: { "x-amz-copy-source": "../s3-adv/docs/hello.txt" },
    status: 404,
  });
  s3Error(foreignCopy, 404, "NoSuchBucket");
  const absoluteCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/copied-from-absolute.txt",
    headers: { "x-amz-copy-source": "/etc/passwd" },
    status: 404,
  });
  s3Error(absoluteCopy, 404, "NoSuchBucket");
  assert.equal(await countFiles("s3-adv"), 2, "no traversal or copy attempt created a row");
  assertNoLeak(folderCopy.text, "traversal copy error");
  assertNoLeak(foreignCopy.text, "foreign copy error");
  passed("key_traversal_s3");

  // An absolute object path is bucket-relative: it can copy the same bucket,
  // never a filesystem path.
  const leadingSlashCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/absolute-ok.txt",
    headers: { "x-amz-copy-source": "/s3-adv/docs/hello.txt" },
  });
  assert.equal(xmlValue(leadingSlashCopy.xml, "ETag"), `&quot;${md5(s3Hello)}&quot;`);

  // Percent-encoded and UTF-8 copy sources decode to the exact logical key.
  const encodedCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/unicode-copy.txt",
    headers: { "x-amz-copy-source": `s3-adv/d%C3%B6s%20sier/%C3%A9vil.txt` },
  });
  assert.equal(xmlValue(encodedCopy.xml, "ETag"), `&quot;${md5(unicodeText)}&quot;`);
  const encodedRead = await signed({ method: "GET", path: "/v1/s3/s3-adv/docs/unicode-copy.txt" });
  assert.ok(Buffer.from(encodedRead.text).equals(unicodeText), "the encoded source resolves to the stored bytes");
  passed("key_encoding_s3_copy_source");

  // -------------------------------------------------------------------------
  // 3. Filename/extension/MIME policy (Storage)
  // -------------------------------------------------------------------------
  for (const [name, bytes, fileId] of [
    ["fake.png", Buffer.from("<html><script>alert(1)</script>"), "fake-png"],
    ["note.txt", Buffer.from("text"), "note-txt"],
    ["fake.svg", Buffer.from("<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>"), "fake-svg"],
  ]) {
    const rejected = await upload("adv-type", name, bytes, { fileId, status: 400 });
    assert.equal(rejected.model?.type, "storage_file_type_unsupported");
    assert.equal(rejected.model?.message, "File extension not allowed");
    assert.equal(await fileRow("adv-type", fileId), null, name + " leaves no row");
  }
  const realPng = await upload("adv-type", "another.png", png, { fileId: "type-png-second" });
  assert.equal(realPng.model.mimeType, "image/png");
  assert.equal(realPng.model.signature, md5(png));
  passed("mime_allowlist_storage");

  // The stored type is derived from the bytes, never from the filename.
  const html = await upload("adv-public", "page.html", Buffer.from("<!DOCTYPE html><html><script>alert(1)</script></html>"), {
    fileId: "html-page",
  });
  assert.equal(html.model.mimeType, "text/plain", "an HTML body is stored as text/plain");
  const htmlView = await storageBytes("GET", "/storage/buckets/adv-public/files/html-page/view");
  assert.equal(htmlView.headers.get("content-type"), "text/plain");
  assert.equal(htmlView.headers.get("x-content-type-options"), "nosniff");
  assert.equal(htmlView.headers.get("content-security-policy"), "script-src 'none';");
  assert.ok(htmlView.bytes.includes(Buffer.from("<script>")), "the bytes are unchanged; the type is not active");
  passed("mime_sniffing_storage");

  const gif = await upload(
    "adv-media",
    "polyglot.gif",
    Buffer.concat([Buffer.from("GIF89a", "latin1"), Buffer.alloc(10), Buffer.from("<!--<script>alert(1)</script>-->")]),
    { fileId: "polyglot-gif" },
  );
  assert.equal(gif.model.mimeType, "image/gif", "a GIF magic wins over the trailing HTML");
  const gifView = await storageBytes("GET", "/storage/buckets/adv-media/files/polyglot-gif/view");
  assert.equal(gifView.headers.get("content-type"), "image/gif");
  assert.equal(gifView.headers.get("x-content-type-options"), "nosniff");

  const zip = await upload(
    "adv-media",
    "bundle.zip",
    Buffer.concat([Buffer.from("PK\x03\x04", "latin1"), Buffer.from("<html><script>alert(1)</script>")]),
    { fileId: "polyglot-zip" },
  );
  assert.equal(zip.model.mimeType, "application/zip");
  const zipView = await storageBytes("GET", "/storage/buckets/adv-media/files/polyglot-zip/view");
  assert.equal(zipView.headers.get("content-type"), "text/plain", "a zip is downgraded when served inline");
  const zipDownload = await storageBytes("GET", "/storage/buckets/adv-media/files/polyglot-zip/download");
  assert.equal(zipDownload.headers.get("content-type"), "application/zip");
  assert.ok((zipDownload.headers.get("content-disposition") ?? "").startsWith("attachment;"));
  passed("polyglot_uploads_never_active");

  const hostileSvg = Buffer.from(
    '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">' +
      '<script>alert(1)</script><style>*{}</style>' +
      '<rect width="10" height="10" fill="#FD366E"/>' +
      '<a xlink:href="javascript:alert(1)"><circle r="1"/></a>' +
      '<use href="https://example.com/x.svg#a"/></svg>',
  );
  const sanitized = await upload("adv-public", "evil.svg", hostileSvg, { fileId: "hostile-svg" });
  assert.equal(sanitized.model.mimeType, "image/svg+xml");
  const sanitizedRow = await fileRow("adv-public", "hostile-svg");
  const storedSvg = Buffer.from(await (await r2.get(sanitizedRow.object_key)).arrayBuffer()).toString("utf8");
  for (const forbidden of ["<script", "<style", "onload", "javascript:", "xlink:href", "example.com"]) {
    assert.ok(!storedSvg.includes(forbidden), "sanitized SVG dropped " + forbidden);
  }
  assert.ok(storedSvg.includes("<rect"), "safe drawing survives");
  assert.notEqual(sanitized.model.signature, md5(hostileSvg), "the signature describes the sanitized bytes");

  const doctype = Buffer.from(
    '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>' +
      '<svg xmlns="http://www.w3.org/2000/svg"><text>&xxe;</text></svg>',
  );
  const xxe = await upload("adv-public", "xxe.svg", doctype, { fileId: "xxe-svg", status: 400 });
  assert.equal(xxe.model.type, "storage_invalid_file");
  assert.equal(xxe.model.message, "The SVG file is not valid XML or contains unsafe content.");
  assert.equal(await fileRow("adv-public", "xxe-svg"), null, "an XXE document leaves no row");

  const broken = await upload("adv-public", "broken.svg", Buffer.from("<svg><script>not closed"), {
    fileId: "broken-svg",
    status: 400,
  });
  assert.equal(broken.model.type, "storage_invalid_file");
  assert.equal(await fileRow("adv-public", "broken-svg"), null);

  const attributes = Array.from({ length: 1100 }, (_, index) => `a${index}="x"`).join(" ");
  const bomb = await upload(
    "adv-public",
    "bomb.svg",
    Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" ${attributes}><rect/></svg>`),
    { fileId: "attr-bomb", status: 400 },
  );
  assert.equal(bomb.model.type, "storage_invalid_file");
  assert.equal(await fileRow("adv-public", "attr-bomb"), null);
  passed("svg_sanitizer_storage");

  // -------------------------------------------------------------------------
  // 4. The same content policy behind SigV4
  // -------------------------------------------------------------------------
  const s3FakePng = await signed({
    method: "PUT",
    path: "/v1/s3/s3-type/fake.png",
    body: Buffer.from("<html><script>alert(1)</script>"),
    headers: { "content-type": "image/png" },
    status: 400,
  });
  s3Error(s3FakePng, 400, "InvalidRequest", "File extension not allowed");
  const s3Text = await signed({
    method: "PUT",
    path: "/v1/s3/s3-type/note.txt",
    body: Buffer.from("text"),
    status: 400,
  });
  s3Error(s3Text, 400, "InvalidRequest", "File extension not allowed");
  const s3RealPng = await signed({
    method: "PUT",
    path: "/v1/s3/s3-type/real.png",
    body: png,
    headers: { "content-type": "image/png" },
  });
  assert.equal(s3RealPng.headers.get("etag"), `"${md5(png)}"`);
  const s3RealRow = await db
    .prepare(
      "SELECT response FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 " +
        "AND json_extract(response, '$.name') = ?3",
    )
    .bind(project, "s3-type", "real.png")
    .first();
  assert.equal(JSON.parse(s3RealRow.response).mimeType, "image/png");
  passed("mime_allowlist_s3");

  const s3Hostile = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/evil.svg",
    body: hostileSvg,
    headers: { "content-type": "image/svg+xml" },
  });
  assert.equal(xmlValue(s3Hostile.xml, "Code"), null);
  const s3SvgRow = await db
    .prepare(
      "SELECT object_key FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 " +
        "AND json_extract(response, '$.name') = ?3",
    )
    .bind(project, "s3-adv", "evil.svg")
    .first();
  const s3SvgBytes = Buffer.from(await (await r2.get(s3SvgRow.object_key)).arrayBuffer()).toString("utf8");
  assert.ok(!s3SvgBytes.includes("<script"), "S3 stores the sanitized SVG");
  assert.ok(!s3SvgBytes.includes("onload"));
  assert.ok(s3SvgBytes.includes("<rect"), "safe drawing survives the S3 sanitizer");

  const s3Xxe = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/xxe.svg",
    body: doctype,
    headers: { "content-type": "image/svg+xml" },
    status: 400,
  });
  s3Error(s3Xxe, 400, "InvalidRequest", "The SVG file is not valid XML or contains unsafe content.");
  const s3Broken = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/broken.svg",
    body: Buffer.from("<svg><script>not closed"),
    headers: { "content-type": "image/svg+xml" },
    status: 400,
  });
  s3Error(s3Broken, 400, "InvalidRequest", "The SVG file is not valid XML or contains unsafe content.");
  passed("svg_sanitizer_s3");

  // Unrestricted buckets still get hardened responses: a stored type is never
  // served with sniffing enabled, and non-inline types are attachments.
  await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/lie.png",
    body: Buffer.from("<html><script>alert(1)</script>"),
    headers: { "content-type": "image/png" },
  });
  const lie = await signed({ method: "GET", path: "/v1/s3/s3-adv/docs/lie.png" });
  assert.equal(lie.headers.get("content-type"), "image/png", "the stored type is not text/html");
  assert.equal(lie.headers.get("x-content-type-options"), "nosniff");
  assert.equal(lie.headers.get("content-security-policy"), "script-src 'none';");

  await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/evil.html",
    body: Buffer.from("<!DOCTYPE html><html><script>alert(1)</script></html>"),
    headers: { "content-type": "text/html" },
  });
  const htmlObject = await signed({ method: "GET", path: "/v1/s3/s3-adv/docs/evil.html" });
  assert.equal(htmlObject.headers.get("content-type"), "text/html");
  assert.ok((htmlObject.headers.get("content-disposition") ?? "").startsWith("attachment;"));
  assert.equal(htmlObject.headers.get("x-content-type-options"), "nosniff");
  assert.equal(htmlObject.headers.get("content-security-policy"), "script-src 'none';");

  const svgObject = await signed({ method: "GET", path: "/v1/s3/s3-adv/docs/evil.svg" });
  assert.ok((svgObject.headers.get("content-disposition") ?? "").startsWith("attachment;"));
  assert.equal(svgObject.headers.get("content-security-policy"), "script-src 'none';");
  passed("response_hardening_s3");

  // -------------------------------------------------------------------------
  // 5. Oversized bodies and chunk abuse
  // -------------------------------------------------------------------------
  const declaredStorage = String(21_000_000);
  const oversizedStorage = await rawRequest({
    method: "POST",
    path: "/v1/storage/buckets/adv-public/files",
    headers: {
      Host: host,
      "Content-Length": declaredStorage,
      "Content-Type": "multipart/form-data; boundary=oversized",
      "x-appwrite-project": project,
      "x-appwrite-key": adminSecret,
    },
  });
  assert.equal(rawStatus(oversizedStorage), 501, oversizedStorage.slice(0, 300));
  assert.ok(oversizedStorage.includes("This upload requires the multipart implementation."), oversizedStorage);
  assert.equal(await countFiles("adv-public"), 8, "the refused body created no row");

  for (const range of ["bytes +0-5242879/10485760", "bytes 1-5242881/10485760", "bytes 0-5242879/52428800001"]) {
    const form = multipart("chunk.bin", Buffer.alloc(10, 0x41), { fileId: "bad-range" });
    const rejected = await storageJson("POST", "/storage/buckets/adv-public/files", {
      body: form.body,
      contentType: form.contentType,
      headers: { "content-range": range },
      status: 400,
    });
    storageError(
      rejected,
      400,
      "storage_invalid_content_range",
      "The content range is invalid. Please check the value of the Content-Range header.",
    );
  }
  passed("oversized_storage_declared");

  const firstChunk = Buffer.alloc(5 * 1024 * 1024, 0x41);
  const secondChunk = Buffer.alloc(5 * 1024 * 1024, 0x43);
  const total = firstChunk.length + secondChunk.length;
  const chunkOne = await upload("adv-public", "chunked.bin", firstChunk, {
    fileId: "chunked-file",
    contentRange: `bytes 0-${firstChunk.length - 1}/${total}`,
  });
  assert.equal(chunkOne.model.chunksTotal, 2);
  assert.equal(chunkOne.model.chunksUploaded, 1);
  const conflicting = await upload("adv-public", "chunked.bin", Buffer.alloc(firstChunk.length, 0x42), {
    fileId: "chunked-file",
    contentRange: `bytes 0-${firstChunk.length - 1}/${total}`,
    status: 409,
  });
  assert.equal(conflicting.model.type, "general_conflict");
  assert.equal(conflicting.model.message, "This chunk was already reserved for different bytes.");
  const retried = await upload("adv-public", "chunked.bin", firstChunk, {
    fileId: "chunked-file",
    contentRange: `bytes 0-${firstChunk.length - 1}/${total}`,
  });
  assert.equal(retried.model.chunksUploaded, 1, "an identical retry is idempotent");
  const partCount = await db
    .prepare("SELECT count(*) AS total FROM platform_storage_parts p JOIN platform_storage_files f " +
      "ON f.object_key = p.object_key WHERE f.project_id = ?1 AND f.id = ?2")
    .bind(project, "chunked-file")
    .first();
  assert.equal(partCount.total, 1, "a retry does not duplicate the part row");
  const chunkTwo = await upload("adv-public", "chunked.bin", secondChunk, {
    fileId: "chunked-file",
    contentRange: `bytes ${firstChunk.length}-${total - 1}/${total}`,
  });
  assert.equal(chunkTwo.model.chunksTotal, 2);
  assert.equal(chunkTwo.model.chunksUploaded, 2);
  assert.equal(chunkTwo.model.sizeOriginal, total);
  assert.equal(chunkTwo.model.signature, md5(Buffer.concat([firstChunk, secondChunk])), "the whole signature is plaintext");
  passed("chunk_range_storage");

  // A header-signed PUT that declares more than the bucket allows is refused
  // from the header, before the body is buffered.
  const oversizedPayload = Buffer.alloc(0);
  const declared = String(40 * 1024 * 1024);
  const date = amzDate();
  const amz = {
    host,
    "x-amz-content-sha256": sha256(oversizedPayload),
    "x-amz-date": date,
  };
  const oversizedAuthorization = sign({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/oversized.txt",
    query: [],
    headers: amz,
    payloadHash: sha256(oversizedPayload),
    date,
    key: adminSecret,
    access: project,
  });
  const oversizedS3 = await rawRequest({
    path: "/v1/s3/s3-adv/docs/oversized.txt",
    headers: {
      Host: host,
      "Content-Length": declared,
      "Content-Type": "text/plain",
      "x-amz-content-sha256": sha256(oversizedPayload),
      "x-amz-date": date,
      Authorization: oversizedAuthorization,
    },
  });
  assert.equal(rawStatus(oversizedS3), 400, oversizedS3.slice(0, 300));
  assert.ok(oversizedS3.includes("<Code>InvalidRequest</Code>"), oversizedS3);
  assert.ok(oversizedS3.includes("The file size is either not valid or exceeds the maximum allowed size."), oversizedS3);
  const oversizedRow = await db
    .prepare(
      "SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 " +
        "AND json_extract(response, '$.name') = ?3",
    )
    .bind(project, "s3-adv", "oversized.txt")
    .first();
  assert.equal(oversizedRow, null, "the oversized S3 body created no row");

  const smallBucket = await signed({
    method: "PUT",
    path: "/v1/s3/adv-max/docs/too-big.bin",
    body: Buffer.alloc(2048, 0x41),
    status: 400,
  });
  s3Error(smallBucket, 400, "InvalidRequest", sizeMessage);
  passed("oversized_s3_declared");

  const substituted = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/substituted.txt",
    body: Buffer.from("body the signature never saw"),
    payloadHash: sha256(Buffer.alloc(0)),
    status: 403,
  });
  s3Error(substituted, 403, "AccessDenied", "Payload hash does not match x-amz-content-sha256.");
  assertNoLeak(substituted.text, "payload mismatch");
  passed("payload_binding_s3");

  // -------------------------------------------------------------------------
  // 6. `aws-chunked` framing
  // -------------------------------------------------------------------------
  const chunkedBody = Buffer.from("5\r\nhello\r\n0\r\n\r\n");
  const chunkedPut = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/chunked.txt",
    body: chunkedBody,
    headers: { "content-encoding": "aws-chunked", "x-amz-decoded-content-length": "5" },
  });
  assert.equal(xmlValue(chunkedPut.xml, "Code"), null);
  const chunkedGet = await signed({ method: "GET", path: "/v1/s3/s3-adv/docs/chunked.txt" });
  assert.equal(chunkedGet.text, "hello", "the decoder stores the decoded body");

  const malformed = [
    [Buffer.from("zz\r\n", "latin1"), "Chunk size is not hexadecimal."],
    [Buffer.from("5\r\nhello", "latin1"), "Chunk data is truncated."],
    [Buffer.from("5\r\nhello\r\n", "latin1"), "Missing final zero-size chunk."],
    [
      Buffer.from("5\r\nhello\r\n0\r\n\r\n", "latin1"),
      "Decoded length does not match x-amz-decoded-content-length.",
      { "x-amz-decoded-content-length": "4" },
    ],
    [
      Buffer.from("5\r\nhello\r\n0\r\nx-amz-checksum-crc32: AAAAAA==\r\n\r\n", "latin1"),
      "CRC32 trailer checksum does not match the decoded payload.",
    ],
  ];
  for (const [body, message, extra] of malformed) {
    const rejected = await signed({
      method: "PUT",
      path: "/v1/s3/s3-adv/docs/malformed.txt",
      body,
      headers: { "content-encoding": "aws-chunked", ...(extra ?? {}) },
      status: 400,
    });
    s3Error(rejected, 400, "InvalidRequest", "Malformed aws-chunked payload. " + message);
    assertNoLeak(rejected.text, "malformed chunk");
  }

  // A presigned request skips the payload hash, which is exactly where a
  // signed-chunk header could otherwise smuggle a second framing.
  const streamingHeader = await s3Fetch("PUT", presigned("PUT", "/v1/s3/s3-adv/docs/streamed.txt"), {
    headers: {
      "x-amz-content-sha256": "STREAMING-AWS4-HMAC-SHA256-PAYLOAD",
      "content-encoding": "aws-chunked",
      "content-type": "text/plain",
    },
    body: Buffer.from("0\r\n\r\n"),
  });
  s3Error(streamingHeader, 400, "InvalidRequest", "Signed aws-chunked payloads are not supported.");
  passed("aws_chunked_s3");

  // -------------------------------------------------------------------------
  // 7. Range and conditional requests
  // -------------------------------------------------------------------------
  const range = await signed({
    method: "GET",
    path: "/v1/s3/s3-adv/docs/hello.txt",
    headers: { range: "bytes=0-4" },
    status: 206,
  });
  assert.equal(range.text, "hello");
  assert.equal(range.headers.get("content-range"), `bytes 0-4/${s3Hello.length}`);
  for (const header of ["bytes=5-2", "bytes=-0", "bytes=0-1,3-4", "bytes=abc-def"]) {
    const rejected = await signed({
      method: "GET",
      path: "/v1/s3/s3-adv/docs/hello.txt",
      headers: { range: header },
      status: 416,
    });
    assert.equal(xmlValue(rejected.xml, "Code"), "InvalidRange", header);
    assert.equal(rejected.headers.get("content-range"), `bytes */${s3Hello.length}`, header);
  }
  const clamped = await signed({
    method: "GET",
    path: "/v1/s3/s3-adv/docs/hello.txt",
    headers: { range: "bytes=0-999999999" },
    status: 206,
  });
  assert.equal(clamped.headers.get("content-length"), String(s3Hello.length));
  const notModified = await signed({
    method: "GET",
    path: "/v1/s3/s3-adv/docs/hello.txt",
    headers: { "if-none-match": `"${md5(s3Hello)}"` },
    status: 304,
  });
  assert.equal(notModified.text, "");
  const precondition = await signed({
    method: "GET",
    path: "/v1/s3/s3-adv/docs/hello.txt",
    headers: { "if-match": `"${"0".repeat(32)}"` },
    status: 412,
  });
  assert.equal(xmlValue(precondition.xml, "Code"), "PreconditionFailed");
  const badSignatureRange = await signed({
    method: "GET",
    path: "/v1/s3/s3-adv/docs/hello.txt",
    headers: { range: "bytes=0-4" },
    key: "standard_synthetic_storage_adversarial_wrong",
    status: 403,
  });
  s3Error(badSignatureRange, 403, "AccessDenied", "Signature does not match.");
  passed("range_s3");

  const privateRange = await storageBytes("GET", "/storage/buckets/adv-private/files/private-file/view", {
    apiKey: null,
    headers: { range: "bytes=0-4" },
    status: 401,
  });
  assert.equal(JSON.parse(privateRange.bytes.toString()).type, "user_unauthorized");
  for (const header of ["bytes=0-1,3-4", "bytes=-0"]) {
    const rejected = await storageJson("GET", "/storage/buckets/adv-public/files/hello-file/view", {
      headers: { range: header },
      status: 416,
    });
    storageError(
      rejected,
      416,
      "storage_invalid_range",
      "The requested range is not satisfiable. Please check the value of the Range header.",
    );
    assert.equal(rejected.headers.get("content-range"), `bytes */${hello.length}`);
  }
  const clampedStorage = await storageBytes("GET", "/storage/buckets/adv-public/files/hello-file/view", {
    headers: { range: "bytes=0-999999" },
    status: 206,
  });
  assert.equal(clampedStorage.headers.get("content-length"), String(hello.length));
  assert.equal(clampedStorage.headers.get("content-range"), `bytes 0-${hello.length - 1}/${hello.length}`);
  assert.ok(clampedStorage.bytes.equals(hello));
  passed("range_storage");

  // -------------------------------------------------------------------------
  // 8. Signed push URLs
  // -------------------------------------------------------------------------
  const nowSeconds = Math.floor(Date.now() / 1000);
  const validPush = pushUrl({
    bucketId: "adv-private",
    fileId: "private-file",
    iat: nowSeconds - 1,
    exp: nowSeconds + 600,
  });
  const validPushResponse = await storageBytes("GET", validPush, { apiKey: null });
  assert.ok(validPushResponse.bytes.equals(privateText), "a valid capability serves the private bytes");
  assert.equal(validPushResponse.headers.get("cache-control"), "private, max-age=3888000");

  const otherFilePush = pushUrl({
    bucketId: "adv-private",
    fileId: "private-other",
    iat: nowSeconds - 1,
    exp: nowSeconds + 600,
  });
  const otherFileRead = await storageBytes("GET", otherFilePush, { apiKey: null });
  assert.ok(otherFileRead.bytes.equals(privateOther), "a token for another file only opens that file");
  const crossFile = await storageBytes("GET", validPush.replace("/private-file/", "/private-other/"), {
    apiKey: null,
    status: 401,
  });
  assert.equal(JSON.parse(crossFile.bytes.toString()).type, "user_unauthorized");
  const foreignProject = await storageBytes("GET", validPush.replace(`project=${project}`, `project=${other}`), {
    apiKey: null,
    status: 401,
  });
  assert.equal(JSON.parse(foreignProject.bytes.toString()).type, "user_unauthorized");

  const cases = [
    ["expiry", retimeJwt(signJwt({ projectId: project, bucketId: "adv-private", fileId: "private-file", iat: nowSeconds - 1, exp: nowSeconds + 600 }), { exp: nowSeconds + 7200 })],
    ["internal", retimeJwt(signJwt({ projectId: project, bucketId: "adv-private", fileId: "private-file", iat: nowSeconds - 1, exp: nowSeconds + 600 }), { internal: true })],
    ["wrong-key", signJwt({ projectId: project, bucketId: "adv-private", fileId: "private-file", iat: nowSeconds - 1, exp: nowSeconds + 600 }, "not-the-instance-key")],
    ["expired", signJwt({ projectId: project, bucketId: "adv-private", fileId: "private-file", iat: nowSeconds - 3600, exp: nowSeconds - 60 })],
    ["future-issued", signJwt({ projectId: project, bucketId: "adv-private", fileId: "private-file", iat: nowSeconds + 600, exp: nowSeconds + 1200 })],
  ];
  for (const [label, token] of cases) {
    const denied = await storageBytes("GET", pushUrl({ bucketId: "adv-private", fileId: "private-file", jwt: token }), {
      apiKey: null,
      status: 401,
    });
    const body = JSON.parse(denied.bytes.toString());
    assert.equal(body.type, "user_unauthorized", label);
    assertNoLeak(denied.bytes, "push denial " + label);
  }
  const missing = await storageBytes("GET", `/v1/storage/buckets/adv-private/files/private-file/push?project=${project}`, {
    apiKey: null,
    status: 401,
  });
  assert.equal(JSON.parse(missing.bytes.toString()).type, "user_unauthorized");
  const longToken = await storageBytes(
    "GET",
    `/v1/storage/buckets/adv-private/files/private-file/push?project=${project}&jwt=${"a".repeat(2049)}`,
    { apiKey: null, status: 401 },
  );
  assert.equal(JSON.parse(longToken.bytes.toString()).type, "user_unauthorized");
  assert.equal(json, "");
  assert.ok(otherFilePush);
  passed("signed_push_urls");

  // -------------------------------------------------------------------------
  // 9. File tokens: expiry, revocation, binding and scope
  // -------------------------------------------------------------------------
  const created = await storageJson("POST", "/tokens/buckets/adv-private/files/private-file", { status: 201 });
  assert.equal(created.json.resourceId, "adv-private:private-file");
  assert.equal(created.json.resourceType, "files");
  assert.equal(created.json.expire, null);
  assert.equal(typeof created.json.secret, "string");
  privateTokenSecret = created.json.secret;
  const tokenRow = await db
    .prepare("SELECT response, resource_internal_id, issued_at FROM platform_file_tokens WHERE project_id = ?1 AND id = ?2")
    .bind(project, created.json.$id)
    .first();
  assert.ok(tokenRow, "the token row exists");
  assert.ok(!tokenRow.response.includes("secret"), "the stored model never carries the signed secret");
  assert.ok(!tokenRow.response.includes(tokenRow.resource_internal_id), "the internal id stays out of the model");

  const tokenRead = await storageBytes(
    "GET",
    `/storage/buckets/adv-private/files/private-file/download?token=${encodeURIComponent(created.json.secret)}`,
    { apiKey: null },
  );
  assert.ok(tokenRead.bytes.equals(privateText));

  const otherFileDenied = await storageBytes(
    "GET",
    `/storage/buckets/adv-private/files/private-other/download?token=${encodeURIComponent(created.json.secret)}`,
    { apiKey: null, status: 401 },
  );
  assert.equal(JSON.parse(otherFileDenied.bytes.toString()).type, "user_unauthorized");
  const metadataDenied = await storageBytes(
    "GET",
    `/storage/buckets/adv-private/files/private-file?token=${encodeURIComponent(created.json.secret)}`,
    { apiKey: null, status: 401 },
  );
  assert.equal(JSON.parse(metadataDenied.bytes.toString()).type, "user_unauthorized");
  const longTokenDenied = await storageJson(
    "GET",
    `/storage/buckets/adv-private/files/private-file/download?token=${"a".repeat(513)}`,
    { apiKey: null, status: 400 },
  );
  storageError(longTokenDenied, 400, "general_argument_invalid", "Invalid `token` param.");

  const tampered = created.json.secret.split(".");
  tampered[1] = base64url(JSON.stringify({ ...JSON.parse(Buffer.from(tampered[1], "base64url").toString()), tokenId: "forged" }));
  const tamperedDenied = await storageBytes(
    "GET",
    `/storage/buckets/adv-private/files/private-file/download?token=${encodeURIComponent(tampered.join("."))}`,
    { apiKey: null, status: 401 },
  );
  assert.equal(JSON.parse(tamperedDenied.bytes.toString()).type, "user_unauthorized");
  const forged = signJwt(
    {
      tokenId: created.json.$id,
      resourceId: "adv-private:private-file",
      resourceInternalId: tokenRow.resource_internal_id,
      resourceType: "files",
      project,
      iat: nowSeconds,
    },
    "not-the-instance-key",
  );
  const forgedDenied = await storageBytes(
    "GET",
    `/storage/buckets/adv-private/files/private-file/download?token=${encodeURIComponent(forged)}`,
    { apiKey: null, status: 401 },
  );
  assert.equal(JSON.parse(forgedDenied.bytes.toString()).type, "user_unauthorized");

  const originalExpiry = await db
    .prepare("SELECT expires_at_ms FROM platform_file_tokens WHERE project_id = ?1 AND id = ?2")
    .bind(project, created.json.$id)
    .first();
  await db
    .prepare("UPDATE platform_file_tokens SET expires_at_ms = ?3 WHERE project_id = ?1 AND id = ?2")
    .bind(project, created.json.$id, Date.now() - 60_000)
    .run();
  const expired = await storageJson(
    "GET",
    `/storage/buckets/adv-private/files/private-file/download?token=${encodeURIComponent(created.json.secret)}`,
    { apiKey: null, status: 404 },
  );
  storageError(expired, 404, "storage_file_not_found", "The requested file could not be found.");
  await db
    .prepare("UPDATE platform_file_tokens SET expires_at_ms = ?3 WHERE project_id = ?1 AND id = ?2")
    .bind(project, created.json.$id, originalExpiry?.expires_at_ms ?? null)
    .run();
  assertNoLeak(expired.text, "expired token", [created.json.secret]);

  const pastExpiry = await storageJson("POST", "/tokens/buckets/adv-private/files/private-file", {
    json: { expire: new Date(Date.now() - 60_000).toISOString() },
    status: 400,
  });
  storageError(
    pastExpiry,
    400,
    "general_argument_invalid",
    "Invalid `expire` param: Value must be valid date in the future",
  );

  const tokenOnly = await storageJson("POST", "/tokens/buckets/adv-private/files/private-file", {
    apiKey: tokenWriteSecret,
    status: 201,
  });
  assert.equal(typeof tokenOnly.json.secret, "string", "tokens.write alone can mint a token");
  const missingScope = await storageJson("POST", "/tokens/buckets/adv-private/files/private-file", {
    apiKey: readerSecret,
    status: 401,
  });
  storageError(
    missingScope,
    401,
    "general_unauthorized_scope",
    `User (role: applications) missing scopes (${JSON.stringify(["tokens.write"])})`,
  );
  const crossProjectToken = await storageJson("POST", "/tokens/buckets/adv-private/files/private-file", {
    apiKey: otherSecret,
    status: 401,
  });
  assert.equal(crossProjectToken.json.type, "user_unauthorized");
  passed("file_tokens");

  // -------------------------------------------------------------------------
  // 10. SigV4 freshness, duplicates, scope and substitution
  // -------------------------------------------------------------------------
  const helloPath = "/v1/s3/s3-adv/docs/hello.txt";
  const skewMessages = "AWS Signature V4 timestamp is outside the allowed time window.";
  for (const offset of [-901, 901]) {
    const stale = await signed({ method: "GET", path: helloPath, date: amzDate(offset), status: 403 });
    s3Error(stale, 403, "AccessDenied", skewMessages);
  }
  const expiredPresigned = await s3Fetch("GET", presigned("GET", helloPath, { date: amzDate(-120), expires: 60 }));
  s3Error(expiredPresigned, 403, "AccessDenied", "AWS Signature V4 presigned URL has expired.");
  const futurePresigned = await s3Fetch("GET", presigned("GET", helloPath, { date: amzDate(901), expires: 60 }));
  s3Error(futurePresigned, 403, "AccessDenied", skewMessages);

  const duplicate = await s3Fetch("GET", presigned("GET", helloPath) + "&X-Amz-Date=19990101T000000Z");
  s3Error(duplicate, 403, "AccessDenied", "Duplicate AWS Signature V4 authentication parameter.");
  const partial = await s3Fetch("GET", presigned("GET", helloPath).replace(/&X-Amz-Expires=60/, ""));
  s3Error(partial, 403, "AccessDenied", "Incomplete AWS Signature V4 query authentication.");
  const scopeDate = amzDate().slice(0, 8);
  const scopeQuery = canonicalQuery([
    ["X-Amz-Algorithm", "AWS4-HMAC-SHA1"],
    ["X-Amz-Credential", `${project}/${scopeDate}/us-east-1/s3/aws4_request`],
    ["X-Amz-Date", amzDate()],
    ["X-Amz-Expires", "60"],
    ["X-Amz-SignedHeaders", "host"],
  ]);
  const wrongAlgorithm = await s3Fetch("GET", `${helloPath}?${scopeQuery}&X-Amz-Signature=${"0".repeat(64)}`);
  s3Error(wrongAlgorithm, 403, "AccessDenied", "Unsupported AWS Signature V4 algorithm.");

  const bothMethods = await s3Fetch("GET", presigned("GET", helloPath), {
    headers: {
      Authorization:
        `AWS4-HMAC-SHA256 Credential=${project}/${scopeDate}/us-east-1/s3/aws4_request, ` +
        "SignedHeaders=host, Signature=" + "0".repeat(64),
    },
  });
  s3Error(bothMethods, 403, "AccessDenied", "Multiple AWS Signature V4 authentication methods were provided.");

  const wrongService = await s3Fetch(
    "GET",
    `${helloPath}?` +
      canonicalQuery([
        ["X-Amz-Algorithm", "AWS4-HMAC-SHA256"],
        ["X-Amz-Credential", `${project}/${scopeDate}/us-east-1/s3x/aws4_request`],
        ["X-Amz-Date", amzDate()],
        ["X-Amz-Expires", "60"],
        ["X-Amz-SignedHeaders", "host"],
      ]) +
      `&X-Amz-Signature=${"0".repeat(64)}`,
  );
  s3Error(wrongService, 403, "AccessDenied", "Invalid AWS Signature V4 credential scope.");

  for (const [expires, message] of [
    ["0", "AWS Signature V4 presigned URL expiry is outside the allowed range."],
    ["604801", "AWS Signature V4 presigned URL expiry is outside the allowed range."],
    ["60s", "Invalid AWS Signature V4 presigned URL expiry."],
  ]) {
    const query = canonicalQuery([
      ["X-Amz-Algorithm", "AWS4-HMAC-SHA256"],
      ["X-Amz-Credential", `${project}/${scopeDate}/us-east-1/s3/aws4_request`],
      ["X-Amz-Date", amzDate()],
      ["X-Amz-Expires", expires],
      ["X-Amz-SignedHeaders", "host"],
    ]);
    const rejected = await s3Fetch("GET", `${helloPath}?${query}&X-Amz-Signature=${"0".repeat(64)}`);
    s3Error(rejected, 403, "AccessDenied", message);
  }

  const mismatchedDateQuery = canonicalQuery([
    ["X-Amz-Algorithm", "AWS4-HMAC-SHA256"],
    ["X-Amz-Credential", `${project}/19990101/us-east-1/s3/aws4_request`],
    ["X-Amz-Date", amzDate()],
    ["X-Amz-Expires", "60"],
    ["X-Amz-SignedHeaders", "host"],
  ]);
  const mismatchedDate = await s3Fetch("GET", `${helloPath}?${mismatchedDateQuery}&X-Amz-Signature=${"0".repeat(64)}`);
  s3Error(mismatchedDate, 403, "AccessDenied", "AWS Signature V4 credential date does not match request timestamp.");

  const uppercaseSignature = await s3Fetch("GET", presigned("GET", helloPath).replace(/X-Amz-Signature=([0-9a-f]+)/, (match, value) => "X-Amz-Signature=" + value.toUpperCase()));
  assert.equal(uppercaseSignature.status, 403);
  assert.equal(xmlValue(uppercaseSignature.xml, "Code"), "AccessDenied");

  const unsignedHeader = await signed({
    method: "GET",
    path: helloPath,
    unsigned: { "x-amz-meta-late": "1" },
    status: 403,
  });
  s3Error(
    unsignedHeader,
    403,
    "AccessDenied",
    "There were headers present in the request which were not signed.",
  );
  const missingHost = await signed({
    method: "GET",
    path: helloPath,
    signedHeaders: ["x-amz-content-sha256", "x-amz-date"],
    status: 403,
  });
  s3Error(missingHost, 403, "AccessDenied", "Incomplete AWS Signature V4 authentication.");
  const unsignedPayload = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/unsigned.txt",
    body: Buffer.from("unsigned"),
    payloadHash: "UNSIGNED-PAYLOAD",
    status: 403,
  });
  s3Error(
    unsignedPayload,
    403,
    "AccessDenied",
    "A header-authenticated request must sign a SHA-256 x-amz-content-sha256 payload hash.",
  );

  // Replay: the same presigned URL is a bearer capability inside its window,
  // but the method and path are part of the canonical request and cannot move.
  const replay = presigned("GET", helloPath);
  const firstReplay = await s3Fetch("GET", replay);
  assert.equal(firstReplay.status, 200);
  assert.ok(Buffer.from(firstReplay.text).equals(s3Hello));
  assert.equal((await s3Fetch("GET", replay)).status, 200);
  const methodSubstitution = await s3Fetch("PUT", replay, { body: Buffer.from("x") });
  s3Error(methodSubstitution, 403, "AccessDenied", "Signature does not match.");
  const pathSubstitution = await s3Fetch("GET", presigned("GET", helloPath).replace("hello.txt", "other.txt"));
  s3Error(pathSubstitution, 403, "AccessDenied", "Signature does not match.");
  assertNoLeak(methodSubstitution.text, "method substitution");
  passed("sigv4_rules");

  // -------------------------------------------------------------------------
  // 11. Cross-project isolation
  // -------------------------------------------------------------------------
  const foreignRead = await storageJson("GET", "/storage/buckets/adv-private/files/private-file", {
    apiKey: otherSecret,
    status: 401,
  });
  assert.equal(foreignRead.json.type, "user_unauthorized");
  assertNoLeak(foreignRead.text, "foreign storage read", [foreignMarker, "private-file"]);
  const foreignProjectHeader = await storageJson("GET", "/storage/buckets/adv-private/files/private-file", {
    targetProject: other,
    status: 401,
  });
  assert.equal(foreignProjectHeader.json.type, "user_unauthorized");
  const foreignUploadForm = multipart("x.txt", Buffer.from("x"), { fileId: "foreign-upload" });
  const foreignUpload = await storageJson("POST", "/storage/buckets/other-bucket/files", {
    body: foreignUploadForm.body,
    contentType: foreignUploadForm.contentType,
    status: 404,
  });
  storageError(foreignUpload, 404, "storage_bucket_not_found", "Storage bucket with the requested ID could not be found.");

  const credentialProject = await signed({
    method: "GET",
    path: helloPath,
    headers: { "x-appwrite-project": other },
    status: 403,
  });
  s3Error(
    credentialProject,
    403,
    "AccessDenied",
    "AWS credential project ID does not belong to the selected project.",
  );
  const foreignBucket = await signed({ method: "GET", path: "/v1/s3/other-bucket", status: 404 });
  s3Error(foreignBucket, 404, "NoSuchBucket");
  const foreignObject = await signed({ method: "GET", path: "/v1/s3/s3-adv/secret.txt", status: 404 });
  s3Error(foreignObject, 404, "NoSuchKey");
  assertNoLeak(foreignObject.text, "foreign object", [foreignMarker]);
  const foreignCopy = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/foreign-copy.txt",
    headers: { "x-amz-copy-source": "other-bucket/secret.txt" },
    status: 404,
  });
  s3Error(foreignCopy, 404, "NoSuchBucket");
  const buckets = await signed({ method: "GET", path: "/v1/s3" });
  assert.ok(!buckets.xml.includes("other-bucket"), "the credential sees only its own buckets");
  assertNoLeak(buckets.text, "bucket listing", [foreignMarker]);

  // A read-only S3 key cannot write, and an upload id never crosses projects.
  const readOnlyWrite = await signed({
    method: "PUT",
    path: "/v1/s3/s3-adv/docs/readonly.txt",
    body: Buffer.from("denied"),
    key: s3ReaderSecret,
    status: 403,
  });
  s3Error(readOnlyWrite, 403, "AccessDenied", "API key is missing required S3 storage scopes.");
  const readOnlyRead = await signed({ method: "GET", path: helloPath, key: s3ReaderSecret });
  assert.ok(Buffer.from(readOnlyRead.text).equals(s3Hello));

  const otherInitiate = await signed({
    method: "POST",
    path: "/v1/s3/other-bucket/cross.txt",
    query: [["uploads", ""]],
    access: other,
    key: otherSecret,
  });
  const otherUploadId = xmlValue(otherInitiate.xml, "UploadId");
  assert.match(otherUploadId, /^[0-9a-f]{32}$/);
  const hijackComplete = await signed({
    method: "POST",
    path: "/v1/s3/s3-multi/cross.txt",
    query: [["uploadId", otherUploadId]],
    body: Buffer.from("<CompleteMultipartUpload></CompleteMultipartUpload>"),
    status: 400,
  });
  s3Error(hijackComplete, 400, "InvalidRequest", "Multipart upload not found.");
  passed("cross_project");

  // S3 refuses buckets whose policy would rewrite the stored bytes.
  for (const bucket of ["adv-encrypted", "adv-gzip", "adv-strip"]) {
    const refused = await signed({ method: "GET", path: `/v1/s3/${bucket}/x.txt`, status: 400 });
    s3Error(
      refused,
      400,
      "InvalidRequest",
      "S3 access requires a bucket with encryption, compression and metadata stripping disabled.",
    );
    assertNoLeak(refused.text, "policy refusal " + bucket);
  }
  passed("s3_policy_refusal");

  // -------------------------------------------------------------------------
  // 12. Encryption envelope tampering and AAD segment swapping
  // -------------------------------------------------------------------------
  const sealedRow = await fileRow("adv-encrypted", "sealed-file");
  assert.equal(sealedRow.state, "ready");
  const sealedModel = JSON.parse(sealedRow.response);
  assert.equal(sealedModel.encryption, true);
  assert.equal(sealedModel.sizeOriginal, plaintext.length);
  assert.ok(sealedModel.sizeActual > plaintext.length, "sizeActual counts the envelope");
  assert.equal(sealedModel["open-ssl-key"], undefined, "the model never carries the wrapped key");
  assert.equal(sealedModel.key, undefined);
  assert.equal(sealedModel.encryptionKey, undefined);

  const sealedObject = await r2.get(sealedRow.object_key);
  const originalCiphertext = Buffer.from(await sealedObject.arrayBuffer());
  const originalMetadata = sealedObject.customMetadata ?? {};
  assert.equal(originalMetadata["open-ssl-cipher"], "aes-256-gcm-segmented");
  assert.ok(!originalCiphertext.includes(Buffer.from(marker)), "R2 holds ciphertext, not the marker");
  const sealedDownload = await storageBytes("GET", "/storage/buckets/adv-encrypted/files/sealed-file/download");
  assert.ok(sealedDownload.bytes.equals(plaintext), "the untampered envelope decrypts");
  assert.equal(sealedDownload.headers.get("open-ssl-key"), null, "no envelope leaks in a header");
  passed("encryption_tamper_baseline");

  const block = 65536 + 28;
  async function rewriteSealed(bytes, metadata) {
    const written = await r2.put(sealedRow.object_key, bytes, {
      httpMetadata: sealedObject.httpMetadata,
      customMetadata: metadata,
    });
    assert.ok(written, "the tampered object was written");
  }
  async function expectDecryptFailure(label) {
    const response = await storageJson("GET", "/storage/buckets/adv-encrypted/files/sealed-file/download", {
      status: 500,
    });
    storageError(response, 500, "general_server_error", "Failed to decrypt the stored file.");
    assertNoLeak(response.text, label);
    assert.ok(!response.text.includes(marker), label + ": no plaintext in an error");
  }

  const flipped = Buffer.from(originalCiphertext);
  flipped[block + 20] ^= 0xff;
  await rewriteSealed(flipped, originalMetadata);
  await expectDecryptFailure("flipped ciphertext");
  passed("encryption_tamper_ciphertext");

  const swapped = Buffer.from(originalCiphertext);
  originalCiphertext.copy(swapped, 0, block, block * 2);
  originalCiphertext.copy(swapped, block, 0, block);
  await rewriteSealed(swapped, originalMetadata);
  await expectDecryptFailure("swapped segments");
  passed("encryption_tamper_aad_swap");

  await rewriteSealed(originalCiphertext.subarray(0, originalCiphertext.length - 16), originalMetadata);
  await expectDecryptFailure("truncated tag");

  await rewriteSealed(originalCiphertext, { ...originalMetadata, "open-ssl-version": "2" });
  await expectDecryptFailure("unknown key version");

  const otherSealedRow = await fileRow("adv-encrypted", "sealed-other");
  const otherSealed = await r2.get(otherSealedRow.object_key);
  const otherMetadata = otherSealed.customMetadata ?? {};
  await rewriteSealed(originalCiphertext, { ...originalMetadata, "open-ssl-key": otherMetadata["open-ssl-key"] });
  await expectDecryptFailure("foreign wrapped key");

  await rewriteSealed(originalCiphertext, { ...originalMetadata, "open-ssl-cipher": "aes-128-gcm" });
  await expectDecryptFailure("unsupported cipher");

  await rewriteSealed(originalCiphertext, originalMetadata);
  const restored = await storageBytes("GET", "/storage/buckets/adv-encrypted/files/sealed-file/download");
  assert.ok(restored.bytes.equals(plaintext), "restoring the envelope restores the read");
  passed("encryption_tamper_key_and_version");

  // A range that addresses ciphertext offsets beyond the plaintext size is
  // refused against the plaintext size, never the encrypted one.
  const beyond = await storageJson("GET", "/storage/buckets/adv-encrypted/files/sealed-file/download", {
    headers: { range: `bytes=${plaintext.length}-${sealedModel.sizeActual}` },
    status: 416,
  });
  storageError(
    beyond,
    416,
    "storage_invalid_range",
    "The requested range is not satisfiable. Please check the value of the Range header.",
  );
  assert.equal(beyond.headers.get("content-range"), `bytes */${plaintext.length}`);
  passed("encryption_range_bounded");

  // -------------------------------------------------------------------------
  // 13. S3 multipart: part substitution and completion hijacking
  // -------------------------------------------------------------------------
  const multipartKey = "mp/assembled.txt";
  const initiated = await signed({
    method: "POST",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [["uploads", ""]],
    headers: { "content-type": "text/plain" },
  });
  const uploadId = xmlValue(initiated.xml, "UploadId");
  assert.match(uploadId, /^[0-9a-f]{32}$/);

  const partOne = Buffer.from("part one bytes\n");
  const partOneEtag = await signed({
    method: "PUT",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [
      ["uploadId", uploadId],
      ["partNumber", "1"],
    ],
    body: partOne,
  });
  const partOneTag = partOneEtag.headers.get("etag");
  assert.equal(partOneTag, `"${md5(partOne)}"`);
  const substitutedPart = await signed({
    method: "PUT",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [
      ["uploadId", uploadId],
      ["partNumber", "1"],
    ],
    body: Buffer.from("part one replacement\n"),
    status: 400,
  });
  s3Error(
    substitutedPart,
    400,
    "InvalidRequest",
    "Part 1 was already uploaded with different content. Start a new multipart upload to change it.",
  );
  const idempotentPart = await signed({
    method: "PUT",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [
      ["uploadId", uploadId],
      ["partNumber", "1"],
    ],
    body: partOne,
  });
  assert.equal(idempotentPart.headers.get("etag"), partOneTag, "an identical part retry is idempotent");

  for (const number of ["0", "10001", "abc"]) {
    const rejected = await signed({
      method: "PUT",
      path: `/v1/s3/s3-multi/${multipartKey}`,
      query: [
        ["uploadId", uploadId],
        ["partNumber", number],
      ],
      body: Buffer.from("x"),
      status: 400,
    });
    s3Error(rejected, 400, "InvalidRequest", "Part number must be an integer between 1 and 10000.");
  }
  const emptyPart = await signed({
    method: "PUT",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [
      ["uploadId", uploadId],
      ["partNumber", "2"],
    ],
    body: Buffer.alloc(0),
    status: 400,
  });
  s3Error(emptyPart, 400, "InvalidRequest", "Part size must be greater than zero.");

  const wrongEtag = await signed({
    method: "POST",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>"${md5(Buffer.from("x"))}"</ETag></Part></CompleteMultipartUpload>`,
    ),
    status: 400,
  });
  s3Error(wrongEtag, 400, "InvalidRequest", "Multipart ETag does not match part 1.");
  const noParts = await signed({
    method: "POST",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [["uploadId", uploadId]],
    status: 400,
  });
  s3Error(noParts, 400, "InvalidRequest", "Multipart upload has no parts.");
  const wrongKey = await signed({
    method: "POST",
    path: "/v1/s3/s3-multi/mp/other.txt",
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>${partOneTag}</ETag></Part></CompleteMultipartUpload>`,
    ),
    status: 400,
  });
  s3Error(wrongKey, 400, "InvalidRequest", "Multipart upload not found.");

  const secondUpload = await signed({
    method: "POST",
    path: "/v1/s3/s3-multi/mp/second.txt",
    query: [["uploads", ""]],
  });
  const secondId = xmlValue(secondUpload.xml, "UploadId");
  await signed({
    method: "PUT",
    path: "/v1/s3/s3-multi/mp/second.txt",
    query: [
      ["uploadId", secondId],
      ["partNumber", "2"],
    ],
    body: Buffer.from("part two\n"),
  });
  const nonContiguous = await signed({
    method: "POST",
    path: "/v1/s3/s3-multi/mp/second.txt",
    query: [["uploadId", secondId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>2</PartNumber><ETag>"${md5(Buffer.from("part two\n"))}"</ETag></Part></CompleteMultipartUpload>`,
    ),
    status: 400,
  });
  s3Error(nonContiguous, 400, "InvalidRequest", "Multipart parts must be contiguous and start at part 1.");
  await signed({
    method: "DELETE",
    path: "/v1/s3/s3-multi/mp/second.txt",
    query: [["uploadId", secondId]],
    status: 204,
  });
  const afterAbort = await signed({
    method: "POST",
    path: "/v1/s3/s3-multi/mp/second.txt",
    query: [["uploadId", secondId]],
    body: Buffer.from("<CompleteMultipartUpload></CompleteMultipartUpload>"),
    status: 400,
  });
  s3Error(afterAbort, 400, "InvalidRequest", "Multipart upload not found.");

  const completed = await signed({
    method: "POST",
    path: `/v1/s3/s3-multi/${multipartKey}`,
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>${partOneTag}</ETag></Part></CompleteMultipartUpload>`,
    ),
  });
  assert.equal(xmlValue(completed.xml, "Code"), null);
  const assembled = await signed({ method: "GET", path: `/v1/s3/s3-multi/${multipartKey}` });
  assert.ok(Buffer.from(assembled.text).equals(partOne), "completion commits the verified part bytes");
  passed("multipart_s3");

  // Replacing the bucket under an upload invalidates the upload id and fences
  // the staged bytes instead of publishing them into the new bucket.
  const fencedUpload = await signed({
    method: "POST",
    path: "/v1/s3/s3-replaced/fenced.txt",
    query: [["uploads", ""]],
  });
  const fencedUploadId = xmlValue(fencedUpload.xml, "UploadId");
  await signed({
    method: "PUT",
    path: "/v1/s3/s3-replaced/fenced.txt",
    query: [
      ["uploadId", fencedUploadId],
      ["partNumber", "1"],
    ],
    body: Buffer.from("staged but never committed\n"),
  });
  const fencedStaging = await db
    .prepare(
      "SELECT object_key, state, reserved_until_ms FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND s3_upload_id = ?3",
    )
    .bind(project, "s3-replaced", fencedUploadId)
    .first();
  assert.ok(fencedStaging, "the multipart staging row exists");
  assert.equal(fencedStaging.state, "uploading");
  assert.equal(await r2.get(fencedStaging.object_key), null, "parts are staged, not readable at the final key");

  await db.prepare("DELETE FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2").bind(project, "s3-replaced").run();
  await signed({ method: "PUT", path: "/v1/s3/s3-replaced" });
  const replacedComplete = await signed({
    method: "POST",
    path: "/v1/s3/s3-replaced/fenced.txt",
    query: [["uploadId", fencedUploadId]],
    body: Buffer.from("<CompleteMultipartUpload></CompleteMultipartUpload>"),
    status: 400,
  });
  s3Error(replacedComplete, 400, "InvalidRequest", "Multipart upload not found.");
  await signed({
    method: "PUT",
    path: "/v1/s3/s3-replaced/fenced.txt",
    body: Buffer.from("replacement bucket object\n"),
  });
  const replacementRead = await signed({ method: "GET", path: "/v1/s3/s3-replaced/fenced.txt" });
  assert.equal(replacementRead.text, "replacement bucket object\n");
  const fencedRow = await db
    .prepare("SELECT object_key, remove_after_ms FROM platform_storage_gc WHERE object_key = ?1")
    .bind(fencedStaging.object_key)
    .first();
  assert.ok(fencedRow, "the removed staging object is in the cleanup ledger");
  assert.ok(
    fencedRow.remove_after_ms > Date.now() + 23 * 60 * 60 * 1000,
    "its deadline is the multipart TTL, so a late part cannot be collected",
  );
  passed("multipart_bucket_replacement_fence");

  // -------------------------------------------------------------------------
  // 14. Storage collector: live rows and deadlines win over stale fences
  // -------------------------------------------------------------------------
  const generation = (await bucketRow("adv-public")).generation;
  const gcResponse = JSON.stringify({
    $id: "gc-live",
    bucketId: "adv-public",
    name: "gc-live.txt",
    folder: "",
    key: "gc-live.txt",
    sizeOriginal: 4,
    sizeActual: 4,
  });
  const abandonedResponse = JSON.stringify({
    $id: "gc-abandoned",
    bucketId: "adv-public",
    name: "gc-abandoned.txt",
    folder: "",
    key: "gc-abandoned.txt",
    sizeOriginal: 4,
    sizeActual: 4,
  });
  const insertFile = db.prepare(
    "INSERT INTO platform_storage_files (project_id, bucket_id, bucket_generation, id, object_key, state, " +
      "reserved_until_ms, actor_id, response) VALUES (?1, ?2, ?3, ?4, ?5, ?6, CAST(?7 AS INTEGER), '', ?8)",
  );
  await r2.put("fullboard/files/gc-live", Buffer.from("live"));
  await r2.put("fullboard/files/gc-orphan", Buffer.from("orph"));
  await r2.put("fullboard/files/gc-future", Buffer.from("futu"));
  await r2.put("fullboard/files/gc-abandoned", Buffer.from("aban"));
  await r2.put("fullboard/files/gc-inflight", Buffer.from("infl"));
  await r2.put("fullboard/files/gc-fenced", Buffer.from("fenc"));
  await db.batch([
    insertFile.bind(project, "adv-public", generation, "gc-live", "fullboard/files/gc-live", "ready", Date.now() + 600_000, gcResponse),
    insertFile.bind(project, "adv-public", generation, "gc-abandoned", "fullboard/files/gc-abandoned", "uploading", Date.now() - 600_000, abandonedResponse),
    insertFile.bind(project, "adv-public", generation, "gc-inflight", "fullboard/files/gc-inflight", "uploading", Date.now() + 600_000, abandonedResponse),
    db.prepare("INSERT INTO platform_storage_gc(object_key, remove_after_ms) VALUES(?, CAST(? AS INTEGER))").bind("fullboard/files/gc-live", 0),
    db.prepare("INSERT INTO platform_storage_gc(object_key, remove_after_ms) VALUES(?, CAST(? AS INTEGER))").bind("fullboard/files/gc-orphan", 0),
    db.prepare("INSERT INTO platform_storage_gc(object_key, remove_after_ms) VALUES(?, CAST(? AS INTEGER))").bind("fullboard/files/gc-future", Date.now() + 3_600_000),
    db.prepare("INSERT INTO platform_storage_gc(object_key, remove_after_ms) VALUES(?, CAST(? AS INTEGER))").bind("fullboard/files/gc-fenced", Date.now() + 3_600_000),
  ]);

  const worker = await runtime.getWorker();
  const cron = async () => {
    const result = await worker.scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
    assert.equal(result.outcome, "ok", "the scheduled handler must complete");
  };
  await cron();
  assert.ok(await r2.get("fullboard/files/gc-live"), "a live row protects its object from a stale GC entry");
  assert.equal(
    (await db.prepare("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key = ?1").bind("fullboard/files/gc-live").first()).total,
    1,
    "the stale entry is kept, not silently dropped",
  );
  assert.equal(await r2.get("fullboard/files/gc-orphan"), null, "an unreferenced object at its deadline is removed");
  assert.equal(
    (await db.prepare("SELECT count(*) AS total FROM platform_storage_gc WHERE object_key = ?1").bind("fullboard/files/gc-orphan").first()).total,
    0,
  );
  assert.ok(await r2.get("fullboard/files/gc-future"), "an object before its deadline is kept");
  assert.ok(await r2.get("fullboard/files/gc-fenced"), "the multipart staging object is kept before its TTL");
  assert.ok(await r2.get("fullboard/files/gc-inflight"), "a fresh reservation is never collected");
  assert.equal(await r2.get("fullboard/files/gc-abandoned"), null, "an expired reservation is collected");
  assert.equal(
    (await db.prepare("SELECT count(*) AS total FROM platform_storage_files WHERE id = ?1").bind("gc-abandoned").first()).total,
    0,
    "the expired reservation row is gone",
  );
  passed("gc_fences");

  await cron();
  assert.ok(await r2.get("fullboard/files/gc-live"), "a second pass is idempotent for live objects");
  assert.ok(await r2.get("fullboard/files/gc-inflight"));
  assert.ok(!(await r2.get("fullboard/files/gc-orphan")), "a second pass does not resurrect a removed object");

  await db
    .prepare("UPDATE platform_storage_gc SET remove_after_ms = 0 WHERE object_key = ?1")
    .bind("fullboard/files/gc-fenced")
    .run();
  await db
    .prepare("UPDATE platform_storage_gc SET remove_after_ms = 0 WHERE object_key = ?1")
    .bind(fencedStaging.object_key)
    .run();
  await cron();
  assert.equal(await r2.get("fullboard/files/gc-fenced"), null, "a reached deadline releases the fence");
  assert.equal(await r2.get(fencedStaging.object_key), null, "the bucket-replacement staging object is collected once due");
  passed("gc_deadline_release");

  // -------------------------------------------------------------------------
  // 15. SSRF in remote fetches
  // -------------------------------------------------------------------------
  const privateUrls = [
    "http://169.254.169.254/latest/meta-data/",
    "http://127.0.0.1:8080/",
    "http://10.0.0.1/",
    "http://192.168.1.1/",
    "http://0.0.0.0/",
    "http://[::1]/",
    "http://[::ffff:127.0.0.1]/",
    "http://localhost/",
    "http://user:pass@example.com/",
    "http://example.com@169.254.169.254/",
    "file:///etc/passwd",
    "gopher://127.0.0.1:6379/_INFO",
  ];
  for (const url of privateUrls) {
    for (const route of ["image", "favicon", "screenshots"]) {
      const rejected = await storageJson("GET", `/avatars/${route}?url=${encodeURIComponent(url)}`, {
        status: 400,
        apiKey: null,
      });
      storageError(rejected, 400, "general_argument_invalid", "Invalid `url` param.");
      assertNoLeak(rejected.text, "avatar ssrf " + route, [url, "169.254", "127.0.0.1"]);
    }
  }
  const badScheme = await storageJson("GET", "/avatars/image?url=ftp%3A%2F%2Fexample.com%2Fa.png", {
    status: 400,
    apiKey: null,
  });
  storageError(badScheme, 400, "general_argument_invalid", "Invalid `url` param.");
  passed("ssrf_avatars");

  for (const url of [
    "http://169.254.169.254/hook",
    "http://127.0.0.1/hook",
    "http://10.0.0.5/hook",
    "http://[::1]/hook",
    "http://localhost/hook",
    "http://request-catcher-webhook:5000/hook",
    "ftp://example.com/hook",
  ]) {
    const rejected = await storageJson("POST", "/webhooks", {
      json: { webhookId: "hook-" + Math.random().toString(36).slice(2, 8), url, name: "x" },
      status: 400,
    });
    storageError(
      rejected,
      400,
      "general_argument_invalid",
      "Invalid `url` param: Value must be a valid URL on a public domain",
    );
    assertNoLeak(rejected.text, "webhook ssrf", [url]);
  }
  const hook = await storageJson("POST", "/webhooks", {
    status: 201,
    json: { webhookId: "hook-public", url: "https://appwrite.io/hook", name: "public", events: ["users.*.create"] },
  });
  assert.equal(hook.json.url, "https://appwrite.io/hook");
  const swapped = await storageJson("PATCH", "/webhooks/hook-public", {
    json: { url: "http://169.254.169.254/hook" },
    status: 400,
  });
  storageError(
    swapped,
    400,
    "general_argument_invalid",
    "Invalid `url` param: Value must be a valid URL on a public domain",
  );
  await storageJson("DELETE", "/webhooks/hook-public", { status: 204 });
  passed("ssrf_webhooks");

  // -------------------------------------------------------------------------
  // 16. Secret and foreign-data sweep
  // -------------------------------------------------------------------------
  assert.notEqual(privateTokenSecret, "");
  const sealedRowAgain = await fileRow("adv-encrypted", "sealed-file");
  assert.ok(!sealedRowAgain.response.includes("open-ssl-key"), "the stored model has no envelope");
  assert.ok(!sealedRowAgain.response.includes(marker), "the stored model has no plaintext");
  const ciphertext = Buffer.from(await (await r2.get(sealedRowAgain.object_key)).arrayBuffer());
  assert.ok(!ciphertext.includes(Buffer.from(marker)), "R2 ciphertext has no plaintext");
  for (const secret of [adminSecret, otherSecret, tokenWriteSecret, s3ReaderSecret, privateTokenSecret, instanceKey]) {
    assert.ok(!ciphertext.includes(Buffer.from(secret)), "ciphertext carries no credential");
  }

  const keyRows = await db
    .prepare("SELECT id, secret_digest, sealed_secret FROM platform_project_keys WHERE project_id = ?1")
    .bind(project)
    .all();
  for (const row of keyRows.results) {
    assert.equal(row.secret_digest.length, 64);
    assert.ok(!row.sealed_secret.includes(adminSecret), "the sealed column is not the plaintext key");
    assert.ok(!row.sealed_secret.includes(row.secret_digest), "the sealed column is not the digest");
  }

  const denial = await storageJson("GET", "/storage/buckets/adv-private/files/private-file", {
    apiKey: otherSecret,
    status: 401,
  });
  assertNoLeak(denial.text, "final denial", [foreignMarker, privateText.toString(), privateTokenSecret]);
  assert.equal(denial.headers.get("x-appwrite-key"), null);

  const s3Denial = await signed({
    method: "GET",
    path: helloPath,
    key: "standard_synthetic_storage_adversarial_wrong",
    status: 403,
  });
  assertNoLeak(s3Denial.text, "final s3 denial");
  assert.ok(!s3Denial.text.includes("Authorization"), "the error never echoes the authorization header");
  passed("secret_leaks");

  process.stdout.write(
    JSON.stringify({
      suite: "adversarial-storage-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}