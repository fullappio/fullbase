// Run: node crates/fullboard/migration/fixtures/s3-gateway-proof.mjs <worker bundle directory> <local D1 persistence directory>
import assert from "node:assert/strict";
import net from "node:net";
import { createCipheriv, createHash, createHmac, randomBytes } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node s3-gateway-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const bundleEntry = resolve(bundle, "index.js");
let host = "127.0.0.1";
const instanceKey = "synthetic-s3-gateway-proof-key";
const project = "s3-proof";
const other = "s3-other";
const bucket = "s3-proof-bucket";
const otherBucket = "other-bucket";
const tempBucket = "s3-temp";
const accessKey = project;
const secret = "standard_s3_gateway_proof_secret";
const readOnlySecret = "standard_s3_gateway_readonly_secret";
const otherSecret = "standard_s3_gateway_other_secret";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "s3-gateway-proof:" + scenario, status: "passed" });

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host,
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
    r2Buckets: ["FILES"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: instanceKey,
    },
  }),
);

// The gateway signs the authority it actually receives. Miniflare assigns the
// port, so take the origin from the started server instead of assuming one.
host = (await runtime.ready).host;

let db;
let r2;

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

function signingKey(key, date) {
  let signing = "AWS4" + key;
  for (const segment of [date, "us-east-1", "s3", "aws4_request"]) {
    signing = createHmac("sha256", signing).update(segment).digest();
  }
  return signing;
}

function signature(stringToSign, key, date) {
  return createHmac("sha256", signingKey(key, date.slice(0, 8))).update(stringToSign).digest("hex");
}

function collapse(value) {
  return String(value).trim().replace(/\s+/g, " ");
}

/**
 * Signs one header-authenticated request the way the AWS SDKs do: every
 * x-amz-* header participates, the payload hash is the real body hash, and the
 * canonical URI is the exact path dispatched.
 */
async function signed({
  method,
  path,
  query = [],
  extraQuery = [],
  body = Buffer.alloc(0),
  headers = {},
  unsigned = {},
  signedHeaders = undefined,
  payloadHash: payloadOverride = undefined,
  key = secret,
  access = accessKey,
  date = amzDate(),
  status = 200,
  expectJson = false,
}) {
  const payloadHash = payloadOverride ?? sha256(body);
  const amz = { host, "x-amz-content-sha256": payloadHash, "x-amz-date": date };
  for (const [name, value] of Object.entries(headers)) {
    if (name.toLowerCase().startsWith("x-amz-")) {
      amz[name.toLowerCase()] = value;
    }
  }
  const names = (signedHeaders ?? Object.keys(amz)).slice().sort();
  const canonicalHeaders = names.map((name) => `${name}:${collapse(amz[name] ?? "")}\n`).join("");
  const canonicalRequest = [
    method,
    path,
    canonicalQuery(query),
    canonicalHeaders,
    names.join(";"),
    payloadHash,
  ].join("\n");
  const scope = `${date.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const stringToSign = `AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha256(canonicalRequest)}`;
  const authorization =
    `AWS4-HMAC-SHA256 Credential=${access}/${scope}, ` +
    `SignedHeaders=${names.join(";")}, Signature=${signature(stringToSign, key, date)}`;
  const requestHeaders = {
    // Miniflare compresses text responses and drops Content-Length unless the
    // client opts out; S3 clients rely on the explicit length.
    "accept-encoding": "identity",
    ...headers,
    ...unsigned,
    "x-amz-content-sha256": payloadHash,
    "x-amz-date": date,
    authorization,
  };
  const dispatched = query.concat(extraQuery);
  const url = `http://${host}${path}${dispatched.length ? "?" + queryString(dispatched) : ""}`;
  const response = await runtime.dispatchFetch(url, {
    method,
    headers: requestHeaders,
    body: matchesBody(method) ? body : undefined,
  });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return {
    status: response.status,
    headers: response.headers,
    text,
    xml: text.startsWith("<?xml") ? text : null,
    json: expectJson && text ? JSON.parse(text) : null,
  };
}

function matchesBody(method) {
  return method === "PUT" || method === "POST";
}

function presignedGet(key, { expires = 60, date = amzDate() } = {}) {
  const scope = `${date.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const parameters = [
    ["X-Amz-Algorithm", "AWS4-HMAC-SHA256"],
    ["X-Amz-Credential", `${accessKey}/${scope}`],
    ["X-Amz-Date", date],
    ["X-Amz-Expires", String(expires)],
    ["X-Amz-SignedHeaders", "host"],
  ];
  const canonical = canonicalQuery(parameters);
  const path = `/v1/s3${key}`;
  const canonicalRequest = ["GET", path, canonical, `host:${host}\n`, "host", "UNSIGNED-PAYLOAD"].join(
    "\n",
  );
  const stringToSign = `AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha256(canonicalRequest)}`;
  return `${path}?${canonical}&X-Amz-Signature=${signature(stringToSign, secret, date)}`;
}

function xmlValue(document, tag) {
  if (!document) {
    return null;
  }
  const start = document.indexOf(`<${tag}>`);
  const end = document.indexOf(`</${tag}>`, start);
  return start < 0 || end < 0 ? null : document.slice(start + tag.length + 2, end);
}

function occurrences(document, tag) {
  return document ? document.split(`<${tag}>`).length - 1 : 0;
}

/**
 * `utopia_auth::secrets::Sealed`: AES-256-GCM over a key derived from the
 * `_APP_OPENSSL_KEY_V1` binding, with the record identity as associated data.
 */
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

async function row(key) {
  return db
    .prepare(
      "SELECT id, object_key, state, response FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND json_extract(response, '$.folder') || json_extract(response, '$.name') = ?3",
    )
    .bind(project, bucket, key)
    .first();
}

async function storedObject(key) {
  const entry = await row(key);
  assert.ok(entry, "D1 has no row for " + key);
  assert.equal(entry.state, "ready");
  assert.ok(entry.object_key.startsWith("fullboard/files/"), "object lives in the shared FILES layout");
  const stored = await r2.get(entry.object_key);
  assert.ok(stored, "R2 has no object for " + key);
  return {
    entry,
    model: JSON.parse(entry.response),
    bytes: Buffer.from(await stored.arrayBuffer()),
    contentType: stored.httpMetadata?.contentType,
  };
}

/**
 * Sends a request that declares a 40 MiB body but only writes a kilobyte. The
 * gateway must answer before the body arrives; a pre-authentication size check
 * would read or wait for it instead.
 */
function rawRequest({ path, headers, bodyBytes = 1024, timeout = 5000 }) {
  return new Promise((resolve, reject) => {
    const [hostname, port] = host.split(":");
    const socket = net.connect({ host: hostname, port: Number(port) }, () => {
      const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}`);
      socket.write(`PUT ${path} HTTP/1.1\r\n${lines.join("\r\n")}\r\n\r\n`);
      socket.write(Buffer.alloc(bodyBytes, 0x61));
    });
    let data = "";
    let timer;
    const finish = () => {
      clearTimeout(timer);
      socket.destroy();
      resolve(data);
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

async function storage(method, path, { body, contentType, json, status = 200 } = {}) {
  const headers = {
    "x-appwrite-project": project,
    "x-appwrite-key": secret,
    "accept-encoding": "identity",
  };
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    headers["content-type"] = contentType;
  }
  const response = await runtime.dispatchFetch(`http://${host}/v1${path}`, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

async function uploadFile(bucketId, fileId, name, bytes) {
  const boundary = "s3-proof-" + randomBytes(8).toString("hex");
  const body = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}\r\n` +
        `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${name}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  return storage("POST", `/storage/buckets/${bucketId}/files`, {
    body,
    contentType: `multipart/form-data; boundary=${boundary}`,
    status: 201,
  });
}

async function totalSize(bucketId) {
  const row = await db
    .prepare("SELECT response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucketId)
    .first();
  return JSON.parse(row.response).totalSize;
}

async function gcEntry(objectKey) {
  return db
    .prepare("SELECT object_key, remove_after_ms FROM platform_storage_gc WHERE object_key = ?1")
    .bind(objectKey)
    .first();
}

async function fenceCount() {
  const row = await db
    .prepare("SELECT count(*) AS total FROM platform_storage_gc WHERE remove_after_ms > 0")
    .first();
  return row.total;
}

async function outboxCount(fileId, action) {
  const row = await db
    .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id = ?1 AND event = ?2")
    .bind(project, `buckets.${bucket}.files.${fileId}.${action}`)
    .first();
  return row.total;
}

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
  await db.batch([
    db.prepare("DELETE FROM platform_storage_files WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_storage_gc"),
    db.prepare("DELETE FROM platform_storage_buckets WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_project_keys WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("DELETE FROM platform_outbox WHERE project_id IN (?, ?)").bind(project, other),
    db.prepare("INSERT OR REPLACE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR REPLACE INTO platform_projects(id) VALUES(?)").bind(other),
  ]);
  const scopes = JSON.stringify(["buckets.read", "buckets.write", "files.read", "files.write"]);
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(project, "key-s3-proof", sha256(secret), scopes, seal(project, "key-s3-proof", secret)),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        project,
        "key-s3-readonly",
        sha256(readOnlySecret),
        JSON.stringify(["buckets.read", "files.read"]),
        seal(project, "key-s3-readonly", readOnlySecret),
      ),
    db
      .prepare(
        "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      )
      .bind(
        other,
        "key-s3-other",
        sha256(otherSecret),
        scopes,
        seal(other, "key-s3-other", otherSecret),
      ),
  ]);

  // Buckets come from the S3 route so an unported endpoint cannot hide here.
  for (const [name, key, access] of [
    [bucket, secret, accessKey],
    [tempBucket, secret, accessKey],
    [otherBucket, otherSecret, other],
  ]) {
    await signed({ method: "PUT", path: `/v1/s3/${name}`, key, access });
  }
  const bucketRow = await db
    .prepare("SELECT response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucket)
    .first();
  assert.equal(JSON.parse(bucketRow.response).encryption, false, "S3 bucket is usable as-is");
  passed("create_bucket");

  // ---- PUT / GET / HEAD / Range ------------------------------------------
  const body = Buffer.from("hello from s3\n");
  const put = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    body,
    headers: {
      "content-type": "text/plain",
      "cache-control": "max-age=60",
      "x-amz-meta-color": "blue",
    },
  });
  assert.equal(put.headers.get("etag"), `"${md5(body)}"`, "PUT returns the md5 ETag");
  assert.equal(put.headers.get("x-amz-server-side-encryption"), null, "no encryption is claimed");

  const stored = await storedObject("docs/hello.txt");
  assert.equal(stored.model.name, "hello.txt");
  assert.equal(stored.model.folder, "docs/");
  assert.equal(stored.model.key, "docs/hello.txt");
  assert.equal(stored.model.sizeOriginal, body.length);
  assert.equal(stored.model.sizeActual, body.length);
  assert.equal(stored.model.signature, md5(body));
  assert.equal(stored.model.mimeType, "text/plain");
  assert.equal(stored.model.compression, "none");
  assert.equal(stored.model.encryption, false);
  assert.equal(stored.model.metadata.userMetadata.color, "blue");
  assert.equal(stored.model.metadata.cacheControl, "max-age=60");
  assert.ok(stored.bytes.equals(body), "R2 bytes match the PUT payload");
  assert.equal(stored.contentType, "text/plain", "R2 keeps the stored MIME type");
  passed("put_object_storage_mapping");

  // A plaintext S3 object is an ordinary Storage API file: same D1 model and
  // the same R2 object, with no envelope the API would try to open.
  const view = await runtime.dispatchFetch(
    `http://${host}/v1/storage/buckets/${bucket}/files/${stored.entry.id}/view`,
    { headers: { "x-appwrite-project": project, "x-appwrite-key": secret } },
  );
  assert.equal(view.status, 200, await view.clone().text());
  assert.equal(view.headers.get("content-type"), "text/plain");
  assert.ok(Buffer.from(await view.arrayBuffer()).equals(body), "Storage API serves the S3 bytes");
  passed("storage_api_reads_s3_object");

  const get = await signed({ method: "GET", path: `/v1/s3/${bucket}/docs/hello.txt` });
  assert.ok(Buffer.from(get.text).equals(body), "GET returns the stored bytes");
  assert.equal(get.headers.get("content-type"), "text/plain");
  assert.equal(get.headers.get("etag"), `"${md5(body)}"`);
  assert.equal(get.headers.get("accept-ranges"), "bytes");
  assert.equal(get.headers.get("content-length"), String(body.length));
  assert.equal(get.headers.get("x-amz-meta-color"), "blue");
  assert.equal(get.headers.get("cache-control"), "max-age=60");
  assert.ok(get.headers.get("last-modified"), "Last-Modified is emitted");
  passed("get_object_headers");

  const range = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    headers: { range: "bytes=0-4" },
    status: 206,
  });
  assert.equal(range.text, "hello");
  assert.equal(range.headers.get("content-range"), `bytes 0-4/${body.length}`);
  assert.equal(range.headers.get("content-length"), "5");
  const suffix = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    headers: { range: "bytes=-6" },
    status: 206,
  });
  assert.equal(suffix.text, "om s3\n", "suffix ranges address the tail");
  const invalid = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    headers: { range: "bytes=999-1000" },
    status: 416,
  });
  assert.equal(invalid.headers.get("content-range"), `bytes */${body.length}`);
  assert.equal(xmlValue(invalid.xml, "Code"), "InvalidRange");
  passed("range_requests");

  const head = await signed({ method: "HEAD", path: `/v1/s3/${bucket}/docs/hello.txt` });
  assert.equal(head.text, "", "HEAD has no body");
  assert.equal(head.headers.get("content-length"), String(body.length));
  assert.equal(head.headers.get("etag"), `"${md5(body)}"`);
  assert.equal(head.headers.get("x-amz-meta-color"), "blue");
  const notModified = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    headers: { "if-none-match": `"${md5(body)}"` },
    status: 304,
  });
  assert.equal(notModified.text, "");
  assert.equal(notModified.headers.get("etag"), `"${md5(body)}"`);
  passed("head_object_and_conditional");

  // ---- Listing, buckets, copy, presigned ---------------------------------
  const list = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}`,
    query: [
      ["list-type", "2"],
      ["prefix", "docs/"],
    ],
  });
  assert.equal(xmlValue(list.xml, "KeyCount"), "1");
  assert.equal(xmlValue(list.xml, "Name"), bucket);
  assert.ok(list.xml.includes("<Key>docs/hello.txt</Key>"), "list carries the object key");
  assert.equal(xmlValue(list.xml, "ETag"), `&quot;${md5(body)}&quot;`);
  const delimited = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}`,
    query: [["delimiter", "/"]],
  });
  assert.ok(delimited.xml.includes("<CommonPrefixes><Prefix>docs/</Prefix></CommonPrefixes>"));
  passed("list_objects_v2_and_delimiter");

  const buckets = await signed({ method: "GET", path: "/v1/s3" });
  assert.ok(buckets.xml.includes(`<Name>${bucket}</Name>`), "ListBuckets carries the bucket");
  const headBucket = await signed({ method: "HEAD", path: `/v1/s3/${bucket}` });
  assert.equal(headBucket.text, "");
  passed("list_and_head_buckets");

  const copied = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/copy.txt`,
    headers: { "x-amz-copy-source": `${bucket}/docs/hello.txt` },
  });
  assert.equal(xmlValue(copied.xml, "ETag"), `&quot;${md5(body)}&quot;`);
  const copy = await signed({ method: "GET", path: `/v1/s3/${bucket}/docs/copy.txt` });
  assert.ok(Buffer.from(copy.text).equals(body), "copies keep the source bytes");
  passed("copy_object");

  // ---- Replacement is one D1 transaction --------------------------------
  const original = await storedObject("docs/hello.txt");
  const second = Buffer.from("second version of the object\n");
  const totalBeforeReplace = await totalSize(bucket);
  const updatesBefore = await outboxCount(original.entry.id, "update");
  await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    body: second,
    headers: { "content-type": "text/plain" },
  });
  const replaced = await storedObject("docs/hello.txt");
  assert.equal(replaced.entry.id, original.entry.id, "a replacement keeps the file id");
  assert.notEqual(replaced.entry.object_key, original.entry.object_key, "a replacement writes a new object");
  assert.equal(replaced.model.signature, md5(second));
  assert.equal(await totalSize(bucket), totalBeforeReplace - body.length + second.length);
  assert.ok(await gcEntry(original.entry.object_key), "the previous version is queued for cleanup");
  assert.equal(await gcEntry(replaced.entry.object_key), null, "the committed version is not queued");
  assert.equal(await outboxCount(original.entry.id, "update"), updatesBefore + 1);
  passed("replacement_is_atomic");

  // Forcing the bucket-total statement to fail aborts the whole batch: the row
  // keeps version 2, the total is unchanged, no event is published, and the R2
  // object written before the batch stays fenced for the collector.
  await db
    .prepare(
      `CREATE TRIGGER s3_reject_total BEFORE UPDATE OF response ON platform_storage_buckets
       WHEN NEW.id = '${bucket}' BEGIN SELECT RAISE(ABORT, 'injected total failure'); END`,
    )
    .run();
  const third = Buffer.from("third version of the object\n");
  const beforeRow = await db
    .prepare("SELECT object_key, response FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3")
    .bind(project, bucket, original.entry.id)
    .first();
  const totalBeforeFailure = await totalSize(bucket);
  const fencedBefore = await fenceCount();
  const updatesBeforeFailure = await outboxCount(original.entry.id, "update");
  const failed = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    body: third,
    headers: { "content-type": "text/plain" },
    status: 500,
  });
  assert.equal(xmlValue(failed.xml, "Code"), "InternalError");
  const afterRow = await db
    .prepare("SELECT object_key, response FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3")
    .bind(project, bucket, original.entry.id)
    .first();
  assert.equal(afterRow.object_key, beforeRow.object_key, "the failed batch keeps the committed object");
  assert.equal(afterRow.response, beforeRow.response, "the failed batch keeps the committed model");
  assert.equal(await totalSize(bucket), totalBeforeFailure, "the failed batch keeps the bucket total");
  assert.equal(await fenceCount(), fencedBefore + 1, "the R2 object written before the failed batch is fenced");
  assert.equal(await outboxCount(original.entry.id, "update"), updatesBeforeFailure, "the failed batch publishes no event");
  await db.prepare("DROP TRIGGER s3_reject_total").run();
  await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    body: third,
    headers: { "content-type": "text/plain" },
  });
  const retried = await storedObject("docs/hello.txt");
  assert.equal(retried.model.signature, md5(third));
  assert.equal(await totalSize(bucket), totalBeforeFailure - second.length + third.length);
  assert.equal(await gcEntry(retried.entry.object_key), null, "the retried commit releases its fence");
  passed("failed_batch_keeps_row_and_fences_r2");

  // A copy that replaces an existing key follows the same single transaction.
  const copyBefore = await storedObject("docs/copy.txt");
  const copyTotal = await totalSize(bucket);
  await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/copy.txt`,
    headers: { "x-amz-copy-source": `${bucket}/docs/hello.txt` },
  });
  const copyAfter = await storedObject("docs/copy.txt");
  assert.equal(copyAfter.entry.id, copyBefore.entry.id);
  assert.notEqual(copyAfter.entry.object_key, copyBefore.entry.object_key);
  assert.ok(Buffer.from(copyAfter.bytes).equals(third), "the copy holds the new source bytes");
  assert.ok(await gcEntry(copyBefore.entry.object_key), "the replaced copy is queued");
  assert.equal(await totalSize(bucket), copyTotal - copyBefore.model.sizeOriginal + third.length);
  passed("copy_replacement_is_atomic");

  // Deleting the live copy leaves both the replaced version and the live
  // version in the cleanup ledger, with the total decremented in the trigger.
  const copyTotalBeforeDelete = await totalSize(bucket);
  const deletesBefore = await outboxCount(copyAfter.entry.id, "delete");
  await signed({ method: "DELETE", path: `/v1/s3/${bucket}/docs/copy.txt`, status: 204 });
  assert.equal(await row("docs/copy.txt"), null);
  assert.ok(await gcEntry(copyAfter.entry.object_key), "the deleted version is queued");
  assert.ok(await gcEntry(copyBefore.entry.object_key), "the older copied version is still queued");
  assert.equal(await totalSize(bucket), copyTotalBeforeDelete - third.length);
  assert.equal(await outboxCount(copyAfter.entry.id, "delete"), deletesBefore + 1);
  passed("delete_with_old_object");

  const gone = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/copy.txt`,
    status: 404,
  });
  assert.equal(xmlValue(gone.xml, "Code"), "NoSuchKey");
  passed("missing_key_returns_no_such_key");

  const marker = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/folder/`,
    status: 200,
  });
  assert.equal(marker.text, "");
  await signed({ method: "DELETE", path: `/v1/s3/${bucket}/docs/folder/`, status: 204 });
  assert.equal(await row("docs/folder/"), null, "folder markers are not stored");
  passed("folder_markers");

  // ---- Content policy: SVG sanitization and extension/sniff checks -------
  const unsafeSvg = Buffer.from(
    '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script>' +
      '<rect width="10" height="10" fill="#FD366E"/></svg>',
  );
  await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/unsafe.svg`,
    body: unsafeSvg,
    headers: { "content-type": "image/svg+xml" },
  });
  const storedSvg = await storedObject("docs/unsafe.svg");
  assert.equal(storedSvg.model.mimeType, "image/svg+xml");
  const svgText = storedSvg.bytes.toString("utf8");
  assert.ok(!svgText.includes("<script"), "the stored SVG has no script element");
  assert.ok(svgText.includes("<rect"), "the safe drawing survives sanitization");
  const fetchedSvg = await signed({ method: "GET", path: `/v1/s3/${bucket}/docs/unsafe.svg` });
  assert.ok(!fetchedSvg.text.includes("<script"), "S3 serves the sanitized SVG");
  const brokenSvg = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/broken.svg`,
    body: Buffer.from("<svg><script>not closed"),
    headers: { "content-type": "image/svg+xml" },
    status: 400,
  });
  assert.equal(xmlValue(brokenSvg.xml, "Code"), "InvalidRequest");
  assert.equal(await row("docs/broken.svg"), null, "a rejected SVG leaves no row");

  const mimeBucket = "s3-mime";
  await signed({ method: "PUT", path: `/v1/s3/${mimeBucket}` });
  await db
    .prepare(
      "UPDATE platform_storage_buckets SET response = json_set(response, '$.allowedFileExtensions', json('[\"png\"]')) " +
        "WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project, mimeBucket)
    .run();
  const mismatch = await signed({
    method: "PUT",
    path: `/v1/s3/${mimeBucket}/fake.png`,
    body: Buffer.from("this is not a png"),
    headers: { "content-type": "image/png" },
    status: 400,
  });
  assert.equal(xmlValue(mismatch.xml, "Message"), "File extension not allowed");
  const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
  await signed({
    method: "PUT",
    path: `/v1/s3/${mimeBucket}/real.png`,
    body: png,
    headers: { "content-type": "image/png" },
  });
  const disallowedExtension = await signed({
    method: "PUT",
    path: `/v1/s3/${mimeBucket}/note.txt`,
    body: Buffer.from("text"),
    headers: { "content-type": "text/plain" },
    status: 400,
  });
  assert.equal(xmlValue(disallowedExtension.xml, "Message"), "File extension not allowed");
  passed("content_policy");

  // ---- Multipart upload --------------------------------------------------
  const multipartKey = "docs/multipart.txt";
  const initiated = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [["uploads", ""]],
    headers: { "content-type": "text/plain", "x-amz-meta-origin": "multipart" },
  });
  const uploadId = xmlValue(initiated.xml, "UploadId");
  assert.match(uploadId, /^[0-9a-f]{32}$/, "the upload id is 32 hex characters");
  assert.equal(xmlValue(initiated.xml, "Key"), multipartKey);
  const uploads = await signed({ method: "GET", path: `/v1/s3/${bucket}`, query: [["uploads", ""]] });
  assert.ok(uploads.xml.includes(`<UploadId>${uploadId}</UploadId>`), "list multipart uploads sees it");
  const partBody = Buffer.from("multipart body\n");
  const part = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [
      ["uploadId", uploadId],
      ["partNumber", "1"],
    ],
    body: partBody,
  });
  const partEtag = part.headers.get("etag");
  assert.equal(partEtag, `"${md5(partBody)}"`);
  const listedParts = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [["uploadId", uploadId]],
  });
  assert.equal(xmlValue(listedParts.xml, "PartNumber"), "1");
  assert.equal(xmlValue(listedParts.xml, "ETag").replaceAll("&quot;", '"'), partEtag);

  const incomplete = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      '<CompleteMultipartUpload><Part><PartNumber>2</PartNumber><ETag>"deadbeef"</ETag></Part></CompleteMultipartUpload>',
    ),
    status: 400,
  });
  assert.equal(xmlValue(incomplete.xml, "Code"), "InvalidRequest");

  const completed = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>${partEtag}</ETag></Part></CompleteMultipartUpload>`,
    ),
  });
  const multipartEtag = `"${md5(Buffer.from(md5(partBody), "hex"))}-1"`;
  assert.equal(xmlValue(completed.xml, "ETag").replaceAll("&quot;", '"'), multipartEtag);
  const multipartObject = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/${multipartKey}`,
  });
  assert.ok(Buffer.from(multipartObject.text).equals(partBody), "the completed object has every part");
  assert.equal(multipartObject.headers.get("etag"), multipartEtag);
  assert.equal(multipartObject.headers.get("x-amz-meta-origin"), "multipart");
  const multipartRow = await db
    .prepare(
      "SELECT response FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 " +
        "AND json_extract(response, '$.name') = ?3 AND state = 'ready'",
    )
    .bind(project, bucket, "multipart.txt")
    .first();
  const multipartModel = JSON.parse(multipartRow.response);
  assert.equal(multipartModel.signature, multipartEtag.slice(1, -1));
  assert.equal(multipartModel.sizeOriginal, partBody.length);
  assert.equal(multipartModel.mimeType, "text/plain");
  assert.equal(multipartModel.compression, "none");
  assert.equal(multipartModel.encryption, false);
  // STORAGE-API-ONLY-START
  const multipartView = await runtime.dispatchFetch(
    `http://${host}/v1/storage/buckets/${bucket}/files/${multipartModel.$id}/view`,
    {
      headers: {
        "x-appwrite-project": project,
        "x-appwrite-key": secret,
        "accept-encoding": "identity",
      },
    },
  );
  assert.equal(multipartView.status, 200, await multipartView.clone().text());
  assert.ok(
    Buffer.from(await multipartView.arrayBuffer()).equals(partBody),
    "Storage API serves a multipart object",
  );
  // STORAGE-API-ONLY-END
  const completedAgain = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/${multipartKey}`,
    query: [["uploadId", uploadId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>${partEtag}</ETag></Part></CompleteMultipartUpload>`,
    ),
    status: 400,
  });
  assert.equal(xmlValue(completedAgain.xml, "Code"), "InvalidRequest");

  const secondUpload = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/docs/aborted.txt`,
    query: [["uploads", ""]],
  });
  const abortedId = xmlValue(secondUpload.xml, "UploadId");
  const abortPart = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/aborted.txt`,
    query: [
      ["uploadId", abortedId],
      ["partNumber", "1"],
    ],
    body: Buffer.from("abort me"),
  });
  await signed({
    method: "DELETE",
    path: `/v1/s3/${bucket}/docs/aborted.txt`,
    query: [["uploadId", abortedId]],
    status: 204,
  });
  const afterAbort = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/docs/aborted.txt`,
    query: [["uploadId", abortedId]],
    body: Buffer.from(
      `<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>${abortPart.headers.get("etag")}</ETag></Part></CompleteMultipartUpload>`,
    ),
    status: 400,
  });
  assert.equal(xmlValue(afterAbort.xml, "Code"), "InvalidRequest");
  assert.equal(await row("docs/aborted.txt"), null, "an aborted upload leaves no object");
  const uploadsAfterAbort = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}`,
    query: [["uploads", ""]],
  });
  assert.ok(!uploadsAfterAbort.xml.includes(abortedId), "an aborted upload leaves the listing");
  passed("multipart_upload");

  const badInitiation = await signed({
    method: "POST",
    path: `/v1/s3/${bucket}/docs/denied-multipart.txt`,
    query: [["uploads", ""]],
    key: "standard_wrong_multipart_secret",
    status: 403,
  });
  assert.equal(xmlValue(badInitiation.xml, "Code"), "AccessDenied");
  passed("multipart_invalid_signature");

  // ---- Signature and project isolation failures --------------------------
  const badSignature = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    key: "standard_not_the_secret",
    status: 403,
  });
  assert.equal(xmlValue(badSignature.xml, "Code"), "AccessDenied");
  assert.equal(xmlValue(badSignature.xml, "Message"), "Signature does not match.");
  passed("invalid_signature");

  const unsignedHeader = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    unsigned: { "x-amz-meta-late": "1" },
    status: 403,
  });
  assert.equal(xmlValue(unsignedHeader.xml, "Message"), "There were headers present in the request which were not signed.");
  passed("unsigned_amz_header");

  const unsignedPayload = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/unsigned.txt`,
    body: Buffer.from("unsigned"),
    payloadHash: "UNSIGNED-PAYLOAD",
    status: 403,
  });
  assert.equal(
    xmlValue(unsignedPayload.xml, "Message"),
    "A header-authenticated request must sign a SHA-256 x-amz-content-sha256 payload hash.",
  );
  const missingHost = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    signedHeaders: ["x-amz-content-sha256", "x-amz-date"],
    status: 403,
  });
  assert.equal(xmlValue(missingHost.xml, "Message"), "Incomplete AWS Signature V4 authentication.");
  const missingContentHash = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    signedHeaders: ["host", "x-amz-date"],
    status: 403,
  });
  assert.equal(xmlValue(missingContentHash.xml, "Message"), "Incomplete AWS Signature V4 authentication.");
  const emptyContentHash = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    payloadHash: "",
    status: 403,
  });
  assert.equal(
    xmlValue(emptyContentHash.xml, "Message"),
    "A header in SignedHeaders is missing from the request.",
    "an empty content hash cannot force the body to be read before authentication",
  );
  const streaming = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/streamed.txt`,
    body: Buffer.from("0\r\n\r\n"),
    payloadHash: "STREAMING-UNSIGNED-PAYLOAD-TRAILER",
    headers: { "content-encoding": "aws-chunked" },
    status: 403,
  });
  assert.equal(
    xmlValue(streaming.xml, "Message"),
    "A header-authenticated request must sign a SHA-256 x-amz-content-sha256 payload hash.",
  );
  // Every query parameter is part of the canonical request: adding one after
  // signing must invalidate the signature.
  const addedQuery = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}`,
    query: [["list-type", "2"]],
    extraQuery: [["prefix", "docs/"]],
    status: 403,
  });
  assert.equal(xmlValue(addedQuery.xml, "Code"), "AccessDenied");
  passed("signed_header_rules");

  // Authentication happens before the body is buffered: a request declaring a
  // 40 MiB body is answered before more than a kilobyte is sent.
  const declared = String(40 * 1024 * 1024);
  const unauthRaw = await rawRequest({
    path: `/v1/s3/${bucket}/docs/large.txt`,
    headers: { Host: host, "Content-Length": declared, "Content-Type": "text/plain" },
  });
  assert.equal(Number(unauthRaw.split(" ")[1]), 403, unauthRaw);
  assert.ok(unauthRaw.includes("<Code>AccessDenied</Code>"), unauthRaw);
  const date = amzDate();
  const badRaw = await rawRequest({
    path: `/v1/s3/${bucket}/docs/large.txt`,
    headers: {
      Host: host,
      "Content-Length": declared,
      "Content-Type": "text/plain",
      "x-amz-content-sha256": sha256(Buffer.alloc(0)),
      "x-amz-date": date,
      Authorization:
        `AWS4-HMAC-SHA256 Credential=${accessKey}/${date.slice(0, 8)}/us-east-1/s3/aws4_request, ` +
        `SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=${"0".repeat(64)}`,
    },
  });
  assert.equal(Number(badRaw.split(" ")[1]), 403, badRaw);
  assert.ok(badRaw.includes("Signature does not match."), badRaw);
  assert.equal(await row("docs/large.txt"), null, "neither unauthenticated body is stored");
  const badSmall = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/large.txt`,
    body: Buffer.from("small but unauthenticated"),
    key: "standard_wrong_large_secret",
    status: 403,
  });
  assert.equal(xmlValue(badSmall.xml, "Message"), "Signature does not match.");
  passed("body_read_after_authentication");

  const staleDate = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    date: amzDate(-901),
    status: 403,
  });
  assert.equal(
    xmlValue(staleDate.xml, "Message"),
    "AWS Signature V4 timestamp is outside the allowed time window.",
  );
  const futureDate = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    date: amzDate(901),
    status: 403,
  });
  assert.equal(
    xmlValue(futureDate.xml, "Message"),
    "AWS Signature V4 timestamp is outside the allowed time window.",
  );
  const expiredPresigned = await runtime.dispatchFetch(
    `http://${host}${presignedGet(`/${bucket}/docs/hello.txt`, { date: amzDate(-120), expires: 60 })}`,
    { headers: { "accept-encoding": "identity" } },
  );
  assert.equal(expiredPresigned.status, 403, await expiredPresigned.clone().text());
  assert.equal(
    xmlValue(await expiredPresigned.text(), "Message"),
    "AWS Signature V4 presigned URL has expired.",
  );
  const futurePresigned = await runtime.dispatchFetch(
    `http://${host}${presignedGet(`/${bucket}/docs/hello.txt`, { date: amzDate(901), expires: 60 })}`,
    { headers: { "accept-encoding": "identity" } },
  );
  assert.equal(futurePresigned.status, 403, await futurePresigned.clone().text());
  assert.equal(
    xmlValue(await futurePresigned.text(), "Message"),
    "AWS Signature V4 timestamp is outside the allowed time window.",
  );
  const duplicate = await runtime.dispatchFetch(
    `http://${host}${presignedGet(`/${bucket}/docs/hello.txt`)}&X-Amz-Date=19990101T000000Z`,
    { headers: { "accept-encoding": "identity" } },
  );
  assert.equal(duplicate.status, 403, await duplicate.clone().text());
  assert.equal(
    xmlValue(await duplicate.text(), "Message"),
    "Duplicate AWS Signature V4 authentication parameter.",
  );
  passed("signature_freshness_and_query_binding");

  const wrongProject = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    headers: { "x-appwrite-project": other },
    status: 403,
  });
  assert.equal(
    xmlValue(wrongProject.xml, "Message"),
    "AWS credential project ID does not belong to the selected project.",
    "a named project must match the SigV4 credential",
  );
  const foreignBucket = await signed({ method: "GET", path: `/v1/s3/${otherBucket}`, status: 404 });
  assert.equal(xmlValue(foreignBucket.xml, "Code"), "NoSuchBucket", "buckets stay inside their project");
  const readOnly = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/denied.txt`,
    body: Buffer.from("denied"),
    key: readOnlySecret,
    status: 403,
  });
  assert.equal(xmlValue(readOnly.xml, "Message"), "API key is missing required S3 storage scopes.");
  passed("cross_project_and_scope_denial");

  // ---- Encrypted Storage API object read through S3 ---------------------
  const encryptedBucket = "s3-encrypted";
  const encryptedName = "encrypted.txt";
  const plaintext = Buffer.from(
    Array.from({ length: 150_000 }, (_, index) => 97 + (index % 26)),
  );
  await storage("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId: encryptedBucket,
      name: "S3 encrypted bridge",
      encryption: true,
      compression: "none",
      antivirus: false,
      stripMetadata: false,
      permissions: [],
    },
  });
  const uploaded = await uploadFile(encryptedBucket, "encrypted-file", encryptedName, plaintext);
  const encryptedRow = await db
    .prepare(
      "SELECT object_key FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, encryptedBucket, uploaded["$id"])
    .first();
  const encryptedStored = await r2.get(encryptedRow.object_key);
  assert.equal(
    encryptedStored.customMetadata?.["open-ssl-cipher"],
    "aes-256-gcm-segmented",
    "the Storage API stored an encrypted envelope",
  );
  assert.ok(
    !Buffer.from(await encryptedStored.arrayBuffer()).equals(plaintext),
    "R2 holds ciphertext, not the uploaded plaintext",
  );
  // The reference gateway refuses a bucket whose policy rewrites objects.
  const refused = await signed({
    method: "GET",
    path: `/v1/s3/${encryptedBucket}/${encryptedName}`,
    status: 400,
  });
  assert.equal(xmlValue(refused.xml, "Code"), "InvalidRequest");
  // A later policy change must not turn the old encrypted object into ciphertext.
  await storage("PUT", `/storage/buckets/${encryptedBucket}`, {
    json: { name: "S3 encrypted bridge", encryption: false },
  });
  const decrypted = await signed({
    method: "GET",
    path: `/v1/s3/${encryptedBucket}/${encryptedName}`,
  });
  assert.ok(Buffer.from(decrypted.text).equals(plaintext), "S3 decrypts an API-encrypted object");
  assert.equal(decrypted.headers.get("content-length"), String(plaintext.length));
  const headEncrypted = await signed({
    method: "HEAD",
    path: `/v1/s3/${encryptedBucket}/${encryptedName}`,
  });
  assert.equal(headEncrypted.headers.get("content-length"), String(plaintext.length));
  assert.equal(headEncrypted.text, "");
  const encryptedRange = await signed({
    method: "GET",
    path: `/v1/s3/${encryptedBucket}/${encryptedName}`,
    headers: { range: "bytes=65000-66000" },
    status: 206,
  });
  assert.equal(encryptedRange.text, plaintext.subarray(65000, 66001).toString());
  assert.equal(encryptedRange.headers.get("content-range"), `bytes 65000-66000/${plaintext.length}`);
  passed("encrypted_object_reads_through_s3");

  // ---- Bucket delete -----------------------------------------------------
  await signed({ method: "DELETE", path: `/v1/s3/${tempBucket}`, status: 204 });
  const tempGone = await signed({ method: "GET", path: `/v1/s3/${tempBucket}`, status: 404 });
  assert.equal(xmlValue(tempGone.xml, "Code"), "NoSuchBucket");
  const notEmpty = await signed({ method: "DELETE", path: `/v1/s3/${bucket}`, status: 409 });
  assert.equal(xmlValue(notEmpty.xml, "Code"), "BucketNotEmpty");
  passed("bucket_delete");

  // ---- Unsupported S3 subresources are refused, not mishandled -----------
  const unsupported = await signed({
    method: "GET",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    query: [["tagging", ""]],
    status: 501,
  });
  assert.equal(xmlValue(unsupported.xml, "Code"), "NotImplemented");
  const unsupportedPut = await signed({
    method: "PUT",
    path: `/v1/s3/${bucket}/docs/hello.txt`,
    query: [["restore", ""]],
    status: 501,
  });
  assert.equal(xmlValue(unsupportedPut.xml, "Code"), "NotImplemented");
  passed("unsupported_features_refused");

  process.stdout.write(
    JSON.stringify({
      suite: "s3-gateway-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}