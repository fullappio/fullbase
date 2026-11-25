// Usage: node crates/fullboard/migration/fixtures/storage-encryption-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createDecipheriv, createHash, createHmac } from "node:crypto";
import { gunzipSync } from "node:zlib";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node storage-encryption-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "storage-encryption";
const otherProject = "storage-encryption-other";
const key = "standard_synthetic_storage_encryption_key";
const otherKey = "standard_synthetic_storage_encryption_other_key";
const instanceKey = "synthetic-storage-encryption-key";
const cipherName = "aes-256-gcm-segmented";
const segment = 65536;
const overhead = 12 + 16;
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-encryption-proof:" + scenario, status: "passed" });

function createRuntime(openSslKey, queueName) {
  return new Miniflare(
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
      queueProducers: { EVENTS: queueName },
      queueConsumers: { [queueName]: { maxBatchSize: 20, maxBatchTimeout: 1 } },
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        APP_STORAGE_ANTIVIRUS: "disabled",
        APP_STORAGE_SIGNATURE: "local",
        _APP_OPENSSL_KEY_V1: openSslKey,
        _APP_OPENSSL_KEY_CURRENT: "1",
      },
    }),
  );
}

let runtime = createRuntime(instanceKey, "storage-encryption-events");

let db;
let r2;

function md5(bytes) {
  return createHash("md5").update(bytes).digest("hex");
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest();
}

/** Encrypted size the reference records in `sizeActual`. */
function sealedSize(size) {
  return size + Math.max(1, Math.ceil(size / segment)) * overhead;
}

/**
 * The reference's associated data: version (1) | segment index (u64 big
 * endian) | last (1), `pack('CJC', ...)`.
 */
function associatedData(index, last) {
  const value = Buffer.alloc(10);
  value[0] = 1;
  value.writeBigUInt64BE(BigInt(index), 1);
  value[9] = last ? 1 : 0;
  return value;
}

function open(keyBytes, nonce, sealed, aad) {
  assert.ok(sealed.length >= 16, "ciphertext carries a tag");
  const decipher = createDecipheriv("aes-256-gcm", keyBytes, nonce);
  decipher.setAAD(aad);
  decipher.setAuthTag(sealed.subarray(sealed.length - 16));
  return Buffer.concat([decipher.update(sealed.subarray(0, sealed.length - 16)), decipher.final()]);
}

/** Unwrap the per-file key exactly as `Utopia\Storage\Cipher::unwrap` does. */
function fileKey(metadata) {
  assert.equal(metadata["open-ssl-cipher"], cipherName);
  assert.equal(metadata["open-ssl-version"], "1");
  const wrapped = Buffer.from(metadata["open-ssl-key"], "base64");
  assert.equal(wrapped.length, 12 + 32 + 16, "wrapped key is nonce | ciphertext | tag");
  const fileKey = open(sha256(Buffer.from(instanceKey)), wrapped.subarray(0, 12), wrapped.subarray(12), Buffer.from(cipherName));
  assert.equal(fileKey.length, 32);
  return fileKey;
}

/** Decrypt a whole stored object with the envelope stored beside it. */
function decryptStored(bytes, metadata) {
  const keyBytes = fileKey(metadata);
  const block = segment + overhead;
  const count = Math.max(1, Math.ceil(bytes.length / block));
  const chunks = [];
  for (let index = 0; index < count; index += 1) {
    const stored = bytes.subarray(index * block, Math.min((index + 1) * block, bytes.length));
    assert.ok(stored.length >= overhead, "segment " + index + " carries a nonce and tag");
    chunks.push(open(keyBytes, stored.subarray(0, 12), stored.subarray(12), associatedData(index, index === count - 1)));
  }
  return Buffer.concat(chunks);
}

async function raw(method, path, { body, contentType, json, headers = {}, apiKey = key } = {}) {
  const merged = { "x-appwrite-project": project, ...(apiKey === null ? {} : { "x-appwrite-key": apiKey }), ...headers };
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
  const boundary = "fullboard-storage-encryption-" + uploadSequence;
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

async function upload(bucketId, filename, bytes, { fileId, status = 201, contentRange } = {}) {
  uploadSequence += 1;
  fileId ??= "encrypted-file-" + uploadSequence;
  const { body, contentType } = multipartBody(filename, bytes, { fileId });
  const headers = contentRange ? { "content-range": contentRange, "x-appwrite-id": fileId } : {};
  const response = await raw("POST", `/storage/buckets/${bucketId}/files`, { body, contentType, headers });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`upload ${fileId}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { fileId, model: text ? JSON.parse(text) : null };
}

async function row(bucketId, fileId) {
  return db
    .prepare(
      "SELECT object_key, state, response FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, bucketId, fileId)
    .first();
}

async function object(bucketId, fileId) {
  const entry = await row(bucketId, fileId);
  assert.ok(entry, "D1 has no row for " + fileId);
  assert.equal(entry.state, "ready");
  const stored = await r2.get(entry.object_key);
  assert.ok(stored, "R2 has no object for " + fileId);
  return {
    entry,
    model: JSON.parse(entry.response),
    bytes: Buffer.from(await stored.arrayBuffer()),
    metadata: stored.customMetadata ?? {},
    contentType: stored.httpMetadata?.contentType,
  };
}

async function bucketPolicy(bucketId) {
  const entry = await db
    .prepare("SELECT response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucketId)
    .first();
  assert.ok(entry, "D1 has no bucket " + bucketId);
  return JSON.parse(entry.response);
}

async function createBucket(bucketId, policy = {}) {
  await jsonRequest("DELETE", "/storage/buckets/" + bucketId, { status: 204 }).catch(() => undefined);
  await jsonRequest("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId,
      name: "Encryption proof " + bucketId,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: true,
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

async function body(response) {
  return Buffer.from(await response.arrayBuffer());
}

function signature(fileId) {
  const header = Buffer.from(JSON.stringify({ typ: "JWT", alg: "HS256" })).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  const payload = Buffer.from(
    JSON.stringify({ projectId: project, bucketId: "sealed", fileId, iat: now, exp: now + 600 }),
  ).toString("base64url");
  const mac = createHmac("sha256", instanceKey).update(header + "." + payload).digest("base64url");
  return header + "." + payload + "." + mac;
}

const plaintext = Buffer.from(
  Array.from(
    { length: 2048 },
    (_, index) => `row ${index}: the quick brown fox jumps over the lazy dog and returns to the den\n`,
  ).join(""),
);

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(otherProject),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(
        project,
        digest,
        JSON.stringify(["files.read", "files.write", "buckets.read", "buckets.write", "health.read"]),
      ),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(otherProject, createHash("sha256").update(otherKey).digest("hex"), JSON.stringify(["files.read"])),
  ]);
  await createBucket("sealed");
  await createBucket("packed", { compression: "gzip" });
  await createBucket("switching");
  await createBucket("zstd-sealed", { compression: "zstd" });
  await createBucket("scan-disabled", { encryption: false, antivirus: true });

  // A file larger than one segment: the plaintext is split, every segment is
  // sealed on its own and `sizeActual` counts the nonces and tags.
  assert.ok(plaintext.length > segment * 2, "the fixture spans three segments");
  const sealedUpload = await upload("sealed", "report.txt", plaintext, { fileId: "text-sealed" });
  const sealed = await object("sealed", "text-sealed");
  assert.equal(sealedUpload.model.encryption, true);
  assert.equal(sealed.model.encryption, true);
  assert.equal(sealed.model.sizeOriginal, plaintext.length);
  assert.equal(sealed.model.sizeActual, sealedSize(plaintext.length), "sizeActual is the encrypted size");
  assert.equal(sealed.model.signature, md5(plaintext), "signature describes the plaintext");
  assert.equal(sealed.model.mimeType, "text/plain");
  assert.equal(sealed.bytes.length, sealedSize(plaintext.length));
  assert.ok(!sealed.bytes.equals(plaintext), "R2 stores ciphertext");
  assert.ok(!sealed.bytes.includes(Buffer.from("quick brown fox")), "no plaintext run survives in R2");
  assert.equal(sealed.metadata["open-ssl-cipher"], cipherName);
  assert.equal(sealed.metadata["open-ssl-version"], "1");
  assert.ok(sealed.metadata["open-ssl-key"], "the wrapped file key is stored beside the object");
  assert.ok(decryptStored(sealed.bytes, sealed.metadata).equals(plaintext), "envelope matches the reference");
  assert.equal(sealed.contentType, "text/plain", "R2 keeps the original MIME type");
  passed("encrypted_upload_sizes_signature_and_envelope");

  const download = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download");
  assert.equal(download.status, 200);
  assert.ok((await body(download)).equals(plaintext), "download decrypts the whole object");
  const view = await raw("GET", "/storage/buckets/sealed/files/text-sealed/view");
  assert.equal(view.status, 200);
  assert.ok((await body(view)).equals(plaintext), "view decrypts the whole object");
  const model = await jsonRequest("GET", "/storage/buckets/sealed/files/text-sealed");
  assert.equal(model.encryption, true);
  assert.equal(model.sizeActual, sealedSize(plaintext.length));
  passed("download_view_and_model");

  const first = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", {
    headers: { range: "bytes=13-42" },
  });
  assert.equal(first.status, 206);
  assert.equal(first.headers.get("content-range"), `bytes 13-42/${plaintext.length}`);
  assert.ok((await body(first)).equals(plaintext.subarray(13, 43)), "Range inside the first segment");
  const across = await raw("GET", "/storage/buckets/sealed/files/text-sealed/view", {
    headers: { range: `bytes=${segment - 6}-${segment + 5}` },
  });
  assert.equal(across.status, 206);
  assert.equal(across.headers.get("content-range"), `bytes ${segment - 6}-${segment + 5}/${plaintext.length}`);
  assert.ok(
    (await body(across)).equals(plaintext.subarray(segment - 6, segment + 6)),
    "Range across a segment boundary decrypts both segments",
  );
  const suffix = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", {
    headers: { range: "bytes=-50" },
  });
  assert.equal(suffix.status, 206);
  assert.equal(
    suffix.headers.get("content-range"),
    `bytes ${plaintext.length - 50}-${plaintext.length - 1}/${plaintext.length}`,
  );
  assert.ok((await body(suffix)).equals(plaintext.subarray(plaintext.length - 50)), "suffix Range decrypts");
  const open2 = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", {
    headers: { range: `bytes=${segment * 2 + 7}-` },
  });
  assert.equal(open2.status, 206);
  assert.ok(
    (await body(open2)).equals(plaintext.subarray(segment * 2 + 7)),
    "open-ended Range from the last segment",
  );
  passed("encrypted_ranges_are_plaintext");

  const pushUrl = "/storage/buckets/sealed/files/text-sealed/push?project=" +
    encodeURIComponent(project) + "&jwt=" + signature("text-sealed");
  const push = await raw("GET", pushUrl);
  assert.equal(push.status, 200);
  assert.ok((await body(push)).equals(plaintext), "push decrypts the whole object");
  const pushRange = await raw("GET", pushUrl, { headers: { range: "bytes=100-199" } });
  assert.equal(pushRange.status, 206);
  assert.ok((await body(pushRange)).equals(plaintext.subarray(100, 200)), "push Range decrypts");
  passed("push_and_push_range");

  // Parts are uploaded as sent; the assembled object is encrypted once, when
  // the last part completes.
  const part = 5 * 1024 * 1024;
  const assembled = Buffer.alloc(part + 1024);
  for (let offset = 0; offset < assembled.length; offset += plaintext.length) {
    plaintext.copy(assembled, offset);
  }
  await upload("sealed", "chunked.txt", assembled.subarray(0, part), {
    fileId: "chunked-encrypted",
    contentRange: `bytes 0-${part - 1}/${assembled.length}`,
  });
  const partial = await row("sealed", "chunked-encrypted");
  assert.ok(partial, "the pending multipart row exists");
  assert.equal(partial.state, "uploading");
  assert.equal(await r2.get(partial.object_key), null, "no assembled object is readable before finalization");
  await upload("sealed", "chunked.txt", assembled.subarray(part), {
    fileId: "chunked-encrypted",
    contentRange: `bytes ${part}-${assembled.length - 1}/${assembled.length}`,
  });
  const chunked = await object("sealed", "chunked-encrypted");
  assert.equal(chunked.model.encryption, true);
  assert.equal(chunked.model.compression, "none");
  assert.equal(chunked.model.sizeOriginal, assembled.length);
  assert.equal(chunked.model.sizeActual, sealedSize(assembled.length), "multipart sizeActual is the sealed size");
  assert.equal(chunked.model.signature, md5(assembled), "multipart signature describes the plaintext");
  assert.equal(chunked.bytes.length, sealedSize(assembled.length));
  assert.ok(decryptStored(chunked.bytes, chunked.metadata).equals(assembled), "the assembled object decrypts");
  const chunkedRange = await raw("GET", "/storage/buckets/sealed/files/chunked-encrypted/download", {
    headers: { range: `bytes=${part - 32}-${part + 31}` },
  });
  assert.equal(chunkedRange.status, 206);
  assert.equal(chunkedRange.headers.get("content-range"), `bytes ${part - 32}-${part + 31}/${assembled.length}`);
  assert.ok(
    (await body(chunkedRange)).equals(assembled.subarray(part - 32, part + 32)),
    "Range across the multipart part boundary",
  );
  passed("multipart_encrypted_after_assembly");

  // Multipart, compression and encryption compose: the assembled plaintext is
  // gzipped once and sealed once, in that order.
  await upload("packed", "chunked-packed.txt", assembled.subarray(0, part), {
    fileId: "chunked-packed",
    contentRange: `bytes 0-${part - 1}/${assembled.length}`,
  });
  await upload("packed", "chunked-packed.txt", assembled.subarray(part), {
    fileId: "chunked-packed",
    contentRange: `bytes ${part}-${assembled.length - 1}/${assembled.length}`,
  });
  const packedChunked = await object("packed", "chunked-packed");
  assert.equal(packedChunked.model.compression, "gzip");
  assert.equal(packedChunked.model.encryption, true);
  assert.equal(packedChunked.model.sizeOriginal, assembled.length);
  assert.equal(packedChunked.model.sizeActual, packedChunked.bytes.length);
  assert.equal(packedChunked.model.signature, md5(assembled), "multipart signature is the plaintext");
  assert.equal(packedChunked.metadata["open-ssl-cipher"], cipherName);
  const packedPlain = decryptStored(packedChunked.bytes, packedChunked.metadata);
  assert.equal(packedPlain[0], 0x1f);
  assert.equal(packedPlain[1], 0x8b);
  assert.ok(gunzipSync(packedPlain).equals(assembled), "decrypt then decompress restores the assembled upload");
  assert.equal(
    packedChunked.model.sizeActual,
    sealedSize(packedPlain.length),
    "sizeActual seals the compressed assembled stream",
  );
  const packedChunkedRange = await raw("GET", "/storage/buckets/packed/files/chunked-packed/download", {
    headers: { range: `bytes=${part - 16}-${part + 15}` },
  });
  assert.equal(packedChunkedRange.status, 206);
  assert.equal(
    packedChunkedRange.headers.get("content-range"),
    `bytes ${part - 16}-${part + 15}/${assembled.length}`,
  );
  assert.ok(
    (await body(packedChunkedRange)).equals(assembled.subarray(part - 16, part + 16)),
    "Range over a multipart gzip+encrypted object slices the plaintext",
  );
  const packedChunkedView = await raw("GET", "/storage/buckets/packed/files/chunked-packed/view");
  assert.equal(packedChunkedView.status, 200);
  assert.ok((await body(packedChunkedView)).equals(assembled), "view decrypts and decompresses the assembly");
  passed("multipart_compression_and_encryption");

  // Encrypted objects do not accept keys from another project, an invalid key,
  // or anonymous access even when the caller knows the file ID.
  const crossProjectKey = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", {
    apiKey: otherKey,
  });
  assert.equal(crossProjectKey.status, 401, "a key from another project is refused");
  assert.equal(JSON.parse(await crossProjectKey.text()).type, "user_unauthorized");
  const wrongKey = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", {
    apiKey: "standard_synthetic_storage_encryption_wrong_key",
  });
  assert.equal(wrongKey.status, 401, "an unknown key is refused");
  const anonymous = await raw("GET", "/storage/buckets/sealed/files/text-sealed/download", { apiKey: null });
  assert.equal(anonymous.status, 401, "anonymous access to an encrypted file is refused");
  passed("wrong_credential_and_cross_project_denied");

  // zstd is not ported: a bucket that asks for it answers 501 before creating
  // a D1 row or an R2 object. The exact message and type are stable.
  const zstd = await upload("zstd-sealed", "zstd.txt", plaintext, { fileId: "zstd-file", status: 501 });
  assert.equal(zstd.model.type, "general_service_unsupported");
  assert.equal(zstd.model.code, 501);
  assert.match(zstd.model.message, /zstd/);
  assert.match(zstd.model.message, /has not been ported/);
  assert.equal(await row("zstd-sealed", "zstd-file"), null, "rejected zstd upload leaves no D1 row");
  const zstdFile = await raw("GET", "/storage/buckets/zstd-sealed/files/zstd-file");
  assert.equal(zstdFile.status, 404, "rejected zstd upload is not addressable");

  // Antivirus is disabled at the instance level even when a bucket records
  // antivirus=true. The health probe reports that state, and no scan or
  // quarantine path runs on upload.
  const health = await jsonRequest("GET", "/health/anti-virus");
  assert.equal(health.status, "disabled");
  assert.equal(health.version, "");
  assert.equal((await bucketPolicy("sealed")).antivirus, false);
  assert.equal((await bucketPolicy("scan-disabled")).antivirus, true);
  await upload("scan-disabled", "scan.txt", plaintext, { fileId: "scan-file" });
  const scanFile = await object("scan-disabled", "scan-file");
  assert.equal(scanFile.entry.state, "ready");
  assert.equal(scanFile.model.encryption, false);
  assert.equal(scanFile.metadata["open-ssl-cipher"], undefined);
  assert.ok(scanFile.bytes.equals(plaintext), "disabled scanning stores the upload unchanged");
  passed("zstd_unsupported_and_antivirus_disabled");

  // Compression runs before encryption: decrypting the object yields a gzip
  // stream, not plaintext.
  const compressible = Buffer.from(
    Array.from({ length: 4096 }, (_, index) => `line ${index}: compressible and encrypted at rest\n`).join(""),
  );
  await upload("packed", "log.txt", compressible, { fileId: "text-packed" });
  const packed = await object("packed", "text-packed");
  assert.equal(packed.model.compression, "gzip");
  assert.equal(packed.model.encryption, true);
  assert.equal(packed.model.sizeOriginal, compressible.length);
  assert.equal(packed.model.signature, md5(compressible), "signature still describes the plaintext");
  const compressed = decryptStored(packed.bytes, packed.metadata);
  assert.equal(compressed[0], 0x1f);
  assert.equal(compressed[1], 0x8b);
  assert.ok(gunzipSync(compressed).equals(compressible), "decrypt then decompress restores the upload");
  assert.equal(packed.model.sizeActual, sealedSize(compressed.length), "sizeActual seals the compressed stream");
  assert.equal(packed.bytes.length, sealedSize(compressed.length));
  const packedRange = await raw("GET", "/storage/buckets/packed/files/text-packed/download", {
    headers: { range: "bytes=2048-4095" },
  });
  assert.equal(packedRange.status, 206);
  assert.ok(
    (await body(packedRange)).equals(compressible.subarray(2048, 4096)),
    "Range over compressed and encrypted bytes slices the plaintext",
  );
  const packedFull = await raw("GET", "/storage/buckets/packed/files/text-packed/view");
  assert.equal(packedFull.status, 200);
  assert.ok((await body(packedFull)).equals(compressible), "view decrypts then decompresses");
  const png = readFileSync(resolve(fixtures, "storage-policy-metadata.png"));
  await upload("packed", "picture.png", png, { fileId: "png-packed" });
  const packedPng = await object("packed", "png-packed");
  assert.equal(packedPng.model.mimeType, "image/png");
  assert.equal(packedPng.model.compression, "gzip");
  assert.equal(packedPng.model.encryption, true);
  assert.ok(gunzipSync(decryptStored(packedPng.bytes, packedPng.metadata)).equals(png));
  const preview = await raw("GET", "/storage/buckets/packed/files/png-packed/preview");
  assert.equal(preview.status, 200);
  assert.equal(preview.headers.get("content-type"), "image/png");
  assert.ok(
    (await body(preview))
      .subarray(0, 8)
      .equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])),
    "preview decrypts and decompresses before decoding",
  );
  passed("compression_then_encryption");

  // A policy change never rewrites stored objects: each object's own metadata
  // decides how it is read.
  const before = Buffer.from("uploaded while the bucket asked for encryption\n".repeat(64));
  await upload("switching", "before.txt", before, { fileId: "before-switch" });
  const sealedBefore = await object("switching", "before-switch");
  assert.equal(sealedBefore.model.encryption, true);
  assert.equal(sealedBefore.model.sizeActual, sealedSize(before.length));
  await jsonRequest("PUT", "/storage/buckets/switching", {
    json: { name: "Encryption proof switching", encryption: false, compression: "none" },
  });
  const beforeAfterSwitch = await raw("GET", "/storage/buckets/switching/files/before-switch/download");
  assert.equal(beforeAfterSwitch.status, 200);
  assert.ok((await body(beforeAfterSwitch)).equals(before), "an encrypted object survives a policy change");
  const after = Buffer.from("uploaded after encryption was turned off\n".repeat(64));
  await upload("switching", "after.txt", after, { fileId: "after-switch" });
  const plain = await object("switching", "after-switch");
  assert.equal(plain.model.encryption, false);
  assert.equal(plain.model.sizeActual, after.length);
  assert.ok(plain.bytes.equals(after), "the new object is stored as plaintext");
  assert.equal(plain.metadata["open-ssl-cipher"], undefined);
  await assert.rejects(async () => {
    decryptStored(plain.bytes, plain.metadata);
  });
  await jsonRequest("PUT", "/storage/buckets/switching", {
    json: { name: "Encryption proof switching", encryption: true, compression: "none" },
  });
  const plainAfterSwitch = await raw("GET", "/storage/buckets/switching/files/after-switch/download");
  assert.equal(plainAfterSwitch.status, 200);
  assert.ok((await body(plainAfterSwitch)).equals(after), "a plaintext object survives a policy change");
  const third = Buffer.from("encrypted again after the policy came back\n".repeat(32));
  await upload("switching", "third.txt", third, { fileId: "third-switch" });
  const sealedThird = await object("switching", "third-switch");
  assert.equal(sealedThird.model.encryption, true);
  assert.equal(sealedThird.model.sizeActual, sealedSize(third.length));
  assert.ok(decryptStored(sealedThird.bytes, sealedThird.metadata).equals(third));
  const thirdDownload = await raw("GET", "/storage/buckets/switching/files/third-switch/download");
  assert.ok((await body(thirdDownload)).equals(third));
  passed("policy_change_keeps_old_objects");

  // Bucket `totalSize` follows `sizeActual`, so it counts the encrypted
  // representation, not the plaintext.
  const sealedPolicy = await bucketPolicy("sealed");
  const sealedTotal = [
    sealed.bytes.length,
    chunked.bytes.length,
  ].reduce((sum, size) => sum + size, 0);
  assert.equal(sealedPolicy.totalSize, sealedTotal, "bucket totalSize sums the encrypted sizes");
  const switchingPolicy = await bucketPolicy("switching");
  assert.equal(
    switchingPolicy.totalSize,
    sealedBefore.bytes.length + after.length + sealedThird.bytes.length,
    "totalSize mixes encrypted and plaintext objects by their sizeActual",
  );
  const packedPolicy = await bucketPolicy("packed");
  assert.equal(
    packedPolicy.totalSize,
    packed.bytes.length + packedPng.bytes.length + packedChunked.bytes.length,
    "compressed and encrypted sizes are what totalSize counts",
  );
  passed("bucket_total_size_follows_size_actual");

  // A shipped placeholder key must fail closed exactly like a missing key.
  // Restart with the same persisted D1/R2 state but the placeholder binding.
  await runtime.dispose();
  runtime = createRuntime("your-secret-key", "storage-encryption-placeholder-events");
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
  await createBucket("placeholder-sealed");
  const placeholder = await upload("placeholder-sealed", "secret.txt", plaintext, {
    fileId: "placeholder-file",
    status: 500,
  });
  assert.equal(placeholder.model.type, "general_server_error");
  assert.match(placeholder.model.message, /Encryption key is not configured/);
  assert.match(placeholder.model.message, /_APP_OPENSSL_KEY_V1/);
  assert.equal(await row("placeholder-sealed", "placeholder-file"), null, "placeholder key leaves no D1 row");
  const placeholderPart = await upload("placeholder-sealed", "chunk.bin", Buffer.alloc(16, 0x41), {
    fileId: "placeholder-part",
    status: 500,
    contentRange: "bytes 0-15/16",
  });
  assert.equal(placeholderPart.model.type, "general_server_error");
  assert.match(placeholderPart.model.message, /Encryption key is not configured/);
  assert.equal(await row("placeholder-sealed", "placeholder-part"), null);
  passed("placeholder_key_rejected");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-encryption-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}