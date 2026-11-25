// Usage: node crates/fullboard/migration/fixtures/storage-compression-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";
import { gunzipSync } from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node storage-compression-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "storage-compression";
const key = "standard_synthetic_storage_compression_key";
const jwtKey = "synthetic-storage-compression-key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-compression-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "storage-compression-events" },
    queueConsumers: { "storage-compression-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: jwtKey,
    },
  }),
);

let db;
let r2;

function md5(bytes) {
  return createHash("md5").update(bytes).digest("hex");
}

async function raw(method, path, { body, contentType, json, headers = {} } = {}) {
  const merged = { "x-appwrite-project": project, "x-appwrite-key": key, ...headers };
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    merged["content-type"] = contentType;
  }
  return runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: merged, body });
}

async function jsonRequest(method, path, { status = 200, ...options } = {}) {
  const response = await raw(method, path, options);
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

let uploadSequence = 0;
function multipartBody(filename, bytes, fields) {
  uploadSequence += 1;
  const boundary = "fullboard-storage-compression-" + uploadSequence;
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

async function upload(bucket, filename, bytes, { fileId, status = 201, contentRange } = {}) {
  uploadSequence += 1;
  fileId ??= "compressed-file-" + uploadSequence;
  const { body, contentType } = multipartBody(filename, bytes, { fileId });
  const headers = contentRange ? { "content-range": contentRange } : {};
  if (contentRange) {
    headers["x-appwrite-id"] = fileId;
  }
  const response = await raw("POST", `/storage/buckets/${bucket}/files`, { body, contentType, headers });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`upload ${fileId}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { fileId, model: text ? JSON.parse(text) : null };
}

async function row(bucket, fileId) {
  return db
    .prepare(
      "SELECT object_key, state, response FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, bucket, fileId)
    .first();
}

async function object(bucket, fileId) {
  const entry = await row(bucket, fileId);
  assert.ok(entry, "D1 has no row for " + fileId);
  assert.equal(entry.state, "ready");
  const stored = await r2.get(entry.object_key);
  assert.ok(stored, "R2 has no object for " + fileId);
  return {
    entry,
    model: JSON.parse(entry.response),
    bytes: Buffer.from(await stored.arrayBuffer()),
    contentType: stored.httpMetadata?.contentType,
  };
}

async function createBucket(bucketId, compression, policy = {}) {
  await jsonRequest("DELETE", "/storage/buckets/" + bucketId, { status: 204 }).catch(() => undefined);
  await jsonRequest("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId,
      name: "Compression proof " + bucketId,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression,
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions: [],
      ...policy,
    },
  });
}

async function body(response) {
  return Buffer.from(await response.arrayBuffer());
}

function signature(fileId) {
  const header = Buffer.from(JSON.stringify({ typ: "JWT", alg: "HS256" })).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  const payload = Buffer.from(
    JSON.stringify({ projectId: project, bucketId: "compressed", fileId, iat: now, exp: now + 600 }),
  ).toString("base64url");
  const mac = createHmac("sha256", jwtKey).update(header + "." + payload).digest("base64url");
  return header + "." + payload + "." + mac;
}

const plaintext = Buffer.from(
  Array.from(
    { length: 256 },
    (_, index) => `row ${index}: the quick brown fox jumps over the lazy dog and returns to the den\n`,
  ).join(""),
);

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(
        project,
        digest,
        JSON.stringify(["files.read", "files.write", "buckets.read", "buckets.write", "health.read"]),
      ),
  ]);
  await createBucket("compressed", "gzip");
  await createBucket("plain", "none");
  await createBucket("zstd-bucket", "zstd");
  await createBucket("scan-disabled", "none", { antivirus: true });

  // Compression on a single request: the model and R2 describe the same file.
  await upload("compressed", "report.txt", plaintext, { fileId: "text-gzip" });
  const compressed = await object("compressed", "text-gzip");
  assert.equal(compressed.model.name, "report.txt");
  assert.equal(compressed.model.key, "report.txt");
  assert.equal(compressed.model.mimeType, "text/plain");
  assert.equal(compressed.model.compression, "gzip");
  assert.equal(compressed.model.sizeOriginal, plaintext.length);
  assert.equal(compressed.model.sizeActual, compressed.bytes.length);
  assert.ok(compressed.bytes.length < plaintext.length, "gzip shrank the repetitive text");
  assert.equal(compressed.model.signature, md5(plaintext), "signature describes the plaintext");
  assert.equal(compressed.contentType, "text/plain", "R2 keeps the original MIME type");
  assert.ok(!compressed.bytes.equals(plaintext), "R2 stores compressed bytes");
  assert.ok(gunzipSync(compressed.bytes).equals(plaintext), "R2 bytes decompress to the upload");
  passed("upload_gzip_sizes_and_signature");

  const download = await raw("GET", "/storage/buckets/compressed/files/text-gzip/download");
  assert.equal(download.status, 200);
  assert.equal(download.headers.get("content-type"), "text/plain");
  assert.equal(download.headers.get("accept-ranges"), "bytes");
  assert.ok((await body(download)).equals(plaintext), "download returns the whole plaintext");
  passed("download_full_body");

  const view = await raw("GET", "/storage/buckets/compressed/files/text-gzip/view");
  assert.equal(view.status, 200);
  assert.ok((await body(view)).equals(plaintext), "view returns the whole plaintext");
  passed("view_full_body");

  const range = await raw("GET", "/storage/buckets/compressed/files/text-gzip/download", {
    headers: { range: "bytes=13-42" },
  });
  assert.equal(range.status, 206);
  assert.equal(range.headers.get("content-range"), `bytes 13-42/${plaintext.length}`);
  assert.ok((await body(range)).equals(plaintext.subarray(13, 43)), "download Range slices the plaintext");
  passed("download_range_over_gzip");

  const suffix = await raw("GET", "/storage/buckets/compressed/files/text-gzip/view", {
    headers: { range: "bytes=-24" },
  });
  assert.equal(suffix.status, 206);
  assert.equal(
    suffix.headers.get("content-range"),
    `bytes ${plaintext.length - 24}-${plaintext.length - 1}/${plaintext.length}`,
  );
  assert.ok((await body(suffix)).equals(plaintext.subarray(plaintext.length - 24)), "suffix Range over gzip");
  passed("view_range_over_gzip");

  const pushUrl = "/storage/buckets/compressed/files/text-gzip/push?project=" +
    encodeURIComponent(project) + "&jwt=" + signature("text-gzip");
  const push = await raw("GET", pushUrl);
  assert.equal(push.status, 200);
  assert.equal(push.headers.get("cache-control"), "private, max-age=3888000");
  assert.ok((await body(push)).equals(plaintext), "push returns the whole plaintext");
  const pushRange = await raw("GET", pushUrl, { headers: { range: "bytes=100-199" } });
  assert.equal(pushRange.status, 206);
  assert.ok((await body(pushRange)).equals(plaintext.subarray(100, 200)), "push Range slices the plaintext");
  passed("push_and_push_range");

  // Preview decodes after decompression instead of feeding gzip bytes to the image decoder.
  const png = readFileSync(resolve(fixtures, "storage-policy-metadata.png"));
  await upload("compressed", "picture.png", png, { fileId: "png-gzip" });
  const compressedPng = await object("compressed", "png-gzip");
  assert.equal(compressedPng.model.mimeType, "image/png");
  assert.equal(compressedPng.model.compression, "gzip");
  assert.equal(compressedPng.model.sizeOriginal, png.length);
  assert.equal(compressedPng.model.sizeActual, compressedPng.bytes.length);
  assert.ok(gunzipSync(compressedPng.bytes).equals(png), "stored PNG decompresses to the upload");
  const imageView = await raw("GET", "/storage/buckets/compressed/files/png-gzip/view");
  assert.equal(imageView.status, 200);
  assert.ok((await body(imageView)).equals(png), "image view is the original PNG");
  const preview = await raw("GET", "/storage/buckets/compressed/files/png-gzip/preview");
  assert.equal(preview.status, 200);
  assert.equal(preview.headers.get("content-type"), "image/png");
  const previewBytes = await body(preview);
  assert.ok(previewBytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])));
  passed("preview_after_decompression");

  // A file assembled from two chunks is compressed once, after assembly.
  const chunk = 5 * 1024 * 1024;
  const assembled = Buffer.alloc(chunk + 1024);
  for (let offset = 0; offset < assembled.length; offset += plaintext.length) {
    plaintext.copy(assembled, offset);
  }
  await upload("compressed", "chunked.txt", assembled.subarray(0, chunk), {
    fileId: "chunked-gzip",
    status: 201,
    contentRange: `bytes 0-${chunk - 1}/${assembled.length}`,
  });
  await upload("compressed", "chunked.txt", assembled.subarray(chunk), {
    fileId: "chunked-gzip",
    status: 201,
    contentRange: `bytes ${chunk}-${assembled.length - 1}/${assembled.length}`,
  });
  const chunked = await object("compressed", "chunked-gzip");
  assert.equal(chunked.model.compression, "gzip");
  assert.equal(chunked.model.sizeOriginal, assembled.length);
  assert.equal(chunked.model.sizeActual, chunked.bytes.length);
  assert.equal(chunked.model.chunksTotal, 2);
  assert.equal(chunked.model.signature, md5(assembled), "multipart signature describes the plaintext");
  assert.ok(chunked.bytes.length < assembled.length, "assembled gzip shrank the upload");
  assert.ok(gunzipSync(chunked.bytes).equals(assembled), "stored multipart object decompresses to the upload");
  const chunkedRange = await raw("GET", "/storage/buckets/compressed/files/chunked-gzip/download", {
    headers: { range: `bytes=${chunk - 8}-${chunk + 7}` },
  });
  assert.equal(chunkedRange.status, 206);
  assert.equal(chunkedRange.headers.get("content-range"), `bytes ${chunk - 8}-${chunk + 7}/${assembled.length}`);
  assert.ok((await body(chunkedRange)).equals(assembled.subarray(chunk - 8, chunk + 8)), "multipart Range");
  passed("multipart_gzip_after_assembly");

  // zstd stays an explicit 501, and never leaves a row behind.
  const zstd = await upload("zstd-bucket", "note.txt", plaintext, { fileId: "zstd-file", status: 501 });
  assert.equal(zstd.model.type, "general_service_unsupported");
  assert.equal(zstd.model.code, 501);
  assert.match(zstd.model.message, /zstd/);
  assert.match(zstd.model.message, /has not been ported/);
  assert.equal(await row("zstd-bucket", "zstd-file"), null, "rejected zstd upload leaves no D1 row");
  const zstdFile = await raw("GET", "/storage/buckets/zstd-bucket/files/zstd-file");
  assert.equal(zstdFile.status, 404, "rejected zstd upload is not addressable");
  passed("zstd_unsupported");

  // Antivirus: the instance reports the disabled probe, and a bucket that
  // records antivirus=true still accepts an upload because scanning is
  // disabled. No quarantine path exists in this deployment.
  const health = await jsonRequest("GET", "/health/anti-virus");
  assert.equal(health.status, "disabled");
  assert.equal(health.version, "");
  const compressedPolicy = await jsonRequest("GET", "/storage/buckets/compressed");
  assert.equal(compressedPolicy.antivirus, false);
  const scanPolicy = await jsonRequest("GET", "/storage/buckets/scan-disabled");
  assert.equal(scanPolicy.antivirus, true, "the bucket policy is recorded");
  await upload("scan-disabled", "scan.txt", plaintext, { fileId: "scan-file" });
  const scanFile = await object("scan-disabled", "scan-file");
  assert.equal(scanFile.model.sizeOriginal, plaintext.length);
  assert.ok(scanFile.bytes.equals(plaintext), "disabled scanning stores the upload unchanged");
  passed("antivirus_disabled_probe_and_state");

  // Buckets without compression keep the bytes they receive.
  await upload("plain", "note.txt", plaintext, { fileId: "text-plain" });
  const plain = await object("plain", "text-plain");
  assert.equal(plain.model.compression, "none");
  assert.equal(plain.model.sizeOriginal, plaintext.length);
  assert.equal(plain.model.sizeActual, plaintext.length);
  assert.equal(plain.model.signature, md5(plaintext));
  assert.ok(plain.bytes.equals(plaintext), "none stores the upload unchanged");
  const plainRange = await raw("GET", "/storage/buckets/plain/files/text-plain/view", {
    headers: { range: "bytes=5-14" },
  });
  assert.equal(plainRange.status, 206);
  assert.equal(plainRange.headers.get("content-range"), `bytes 5-14/${plaintext.length}`);
  assert.ok((await body(plainRange)).equals(plaintext.subarray(5, 15)), "none keeps the native R2 range path");
  passed("none_unchanged");

  const bucketRow = await db
    .prepare("SELECT response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, "compressed")
    .first();
  const total = JSON.parse(bucketRow.response).totalSize;
  const expectedTotal = [
    (await object("compressed", "text-gzip")).bytes.length,
    (await object("compressed", "png-gzip")).bytes.length,
    (await object("compressed", "chunked-gzip")).bytes.length,
  ].reduce((sum, size) => sum + size, 0);
  assert.equal(total, expectedTotal, "bucket totalSize follows the compressed sizeActual");
  passed("bucket_total_size_follows_size_actual");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-compression-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}