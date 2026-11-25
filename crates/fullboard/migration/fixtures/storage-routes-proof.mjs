import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node storage-routes-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "storage-routes";
const key = "standard_synthetic_storage_routes_key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-routes-proof:" + scenario, status: "passed" });

function createRuntime(antivirus) {
  return new Miniflare(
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
      queueProducers: { EVENTS: "storage-routes-events" },
      queueConsumers: { "storage-routes-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        APP_STORAGE_ANTIVIRUS: antivirus,
        APP_STORAGE_SIGNATURE: "local",
        _APP_OPENSSL_KEY_V1: "synthetic-storage-routes-key",
      },
    }),
  );
}

let runtime = createRuntime("disabled");

async function raw(method, path, { body, contentType, json, headers = {}, auth = true } = {}) {
  // Miniflare drops Content-Length unless the client opts out of its response
  // compression, as the S3 proof documents; the range contract asserts it.
  const merged = { "x-appwrite-project": project, "accept-encoding": "identity", ...headers };
  if (auth) {
    merged["x-appwrite-key"] = key;
  }
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    merged["content-type"] = contentType;
  }
  return runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: merged, body });
}

async function request(method, path, { status = 200, ...options } = {}) {
  const response = await raw(method, path, options);
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text.length ? JSON.parse(text) : null;
}

async function expectError(response, status, type, message) {
  const text = await response.text();
  assert.equal(response.status, status, `${type}: ${text}`);
  const body = text.length ? JSON.parse(text) : {};
  assert.equal(body.type, type, `${type}: ${text}`);
  if (message) {
    assert.ok(body.message.includes(message), `${type}: ${body.message}`);
  }
  return body;
}

function query(value) {
  return new URLSearchParams({ "queries[]": JSON.stringify(value) }).toString();
}

function queries(...values) {
  return values.map(query).join("&");
}

let uploadSequence = 0;
async function upload(bucket, filename, bytes, fileId, { folder, permissions = [], contentRange, resumeId } = {}) {
  uploadSequence += 1;
  const boundary = "fullboard-storage-routes-" + uploadSequence;
  const fields = [
    `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}`,
    ...(folder === undefined
      ? []
      : [`--${boundary}\r\nContent-Disposition: form-data; name="folder"\r\n\r\n${folder}`]),
    ...permissions.map(
      (permission) =>
        `--${boundary}\r\nContent-Disposition: form-data; name="permissions[]"\r\n\r\n${permission}`,
    ),
  ];
  const body = Buffer.concat([
    Buffer.from(
      fields.join("\r\n") +
        `\r\n--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  const headers = {};
  if (contentRange) headers["content-range"] = contentRange;
  if (resumeId) headers["x-appwrite-id"] = resumeId;
  return raw("POST", `/storage/buckets/${bucket}/files`, {
    body,
    contentType: `multipart/form-data; boundary=${boundary}`,
    headers,
  });
}

async function createBucket(id, options = {}) {
  await raw("DELETE", "/storage/buckets/" + id).catch(() => undefined);
  const bucket = await raw("POST", "/storage/buckets", {
    json: {
      bucketId: id,
      name: "Routes proof " + id,
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions: ['read("any")', 'create("any")', 'update("any")', 'delete("any")'],
      ...options,
    },
  });
  const text = await bucket.text();
  assert.equal(bucket.status, 201, `create bucket ${id}: ${text}`);
  return JSON.parse(text);
}

/** A solid RGB PNG, built here so the fixture stays small and deterministic. */
function png(width, height, colorType = 2) {
  const channels = colorType === 6 ? 4 : 3;
  const row = Buffer.alloc(1 + width * channels);
  for (let x = 0; x < width; x += 1) {
    row[1 + x * channels] = 120;
    row[2 + x * channels] = 40;
    row[3 + x * channels] = 200;
  }
  const raw = Buffer.concat(Array.from({ length: height }, () => row));
  const chunk = (type, data) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const typed = Buffer.concat([Buffer.from(type), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(typed) >>> 0);
    return Buffer.concat([length, typed, crc]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = colorType;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", zlib.deflateSync(raw)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function pngSize(bytes) {
  assert.equal(bytes.readUInt32BE(0), 0x89504e47);
  return [bytes.readUInt32BE(16), bytes.readUInt32BE(20)];
}

const logo = readFileSync(resolve(here, "../../../../packages/image/tests/resources/resize/100x100.png"));
const heic = readFileSync(resolve(here, "../../../../packages/image/tests/resources/resize/100x100.heic"));

try {
  let db = await runtime.getD1Database("PLATFORM");
  const r2 = await runtime.getR2Bucket("FILES");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?,?,?)")
      .bind(
        project,
        createHash("sha256").update(key).digest("hex"),
        JSON.stringify([
          "buckets.read",
          "buckets.write",
          "files.read",
          "files.write",
          "tokens.read",
          "tokens.write",
        ]),
      ),
  ]);

  // Bucket update is a replacement with parameter defaults: an explicit null
  // keeps the current value, an omitted parameter falls back to its default.
  await createBucket("update-bucket", {
    description: "keep me",
    fileSecurity: true,
    encryption: false,
    compression: "gzip",
    maximumFileSize: 123_456,
    stripMetadata: true,
    antivirus: false,
    transformations: false,
  });
  let bucket = await request("PUT", "/storage/buckets/update-bucket", {
    json: {
      name: "Update Bucket",
      maximumFileSize: null,
      compression: null,
      encryption: null,
      stripMetadata: null,
    },
  });
  assert.equal(bucket.maximumFileSize, 123_456);
  assert.equal(bucket.compression, "gzip");
  assert.equal(bucket.encryption, false);
  assert.equal(bucket.stripMetadata, true);
  assert.equal(bucket.description, "keep me");
  bucket = await request("PUT", "/storage/buckets/update-bucket", { json: { name: "Update Bucket" } });
  assert.equal(bucket.maximumFileSize, 30_000_000, "an omitted maximumFileSize uses the plan default");
  assert.equal(bucket.compression, "none");
  assert.equal(bucket.encryption, true);
  assert.equal(bucket.antivirus, true);
  assert.equal(bucket.transformations, true);
  assert.equal(bucket.fileSecurity, false);
  assert.equal(bucket.stripMetadata, true, "an omitted stripMetadata keeps the current value");
  assert.equal(bucket.description, "keep me", "an omitted description keeps the current value");
  assert.deepEqual(bucket.allowedFileExtensions, []);
  await expectError(
    await raw("PUT", "/storage/buckets/update-bucket", { json: { name: "" } }),
    400,
    "general_argument_invalid",
  );
  await expectError(
    await raw("PUT", "/storage/buckets/update-bucket", { json: { name: "Bad", enabled: "false" } }),
    400,
    "general_argument_invalid",
  );
  await expectError(
    await raw("PUT", "/storage/buckets/missing-bucket", { json: { name: "Missing" } }),
    404,
    "storage_bucket_not_found",
  );
  passed("bucket_update_nulls_and_defaults");

  // File update replaces only name and permissions; the extension check uses
  // the bucket policy, and a missing bucket wins over a missing file.
  await createBucket("file-update");
  let response = await upload("file-update", "logo.png", logo, "editable", {
    permissions: ['read("any")'],
  });
  assert.equal(response.status, 201);
  const renamed = await request("PUT", "/storage/buckets/file-update/files/editable", {
    json: {
      name: 'café "report"\\;.html',
      permissions: ['read("any")', 'update("any")', 'delete("any")'],
    },
  });
  assert.equal(renamed.name, 'café "report"\\;.html');
  assert.equal(renamed.key, 'café "report"\\;.html');
  assert.deepEqual(renamed.$permissions, ['read("any")', 'update("any")', 'delete("any")']);
  await createBucket("file-ext", { allowedFileExtensions: ["png"] });
  response = await upload("file-ext", "logo.png", logo, "extension");
  assert.equal(response.status, 201);
  await expectError(
    await raw("PUT", "/storage/buckets/file-ext/files/extension", { json: { name: "renamed.exe" } }),
    400,
    "storage_file_type_unsupported",
  );
  assert.equal(
    (await request("GET", "/storage/buckets/file-ext/files/extension")).name,
    "logo.png",
    "a refused rename leaves the stored name",
  );
  await expectError(
    await raw("PUT", "/storage/buckets/missing/files/extension", { json: { name: "renamed.png" } }),
    404,
    "storage_bucket_not_found",
  );
  await expectError(
    await raw("PUT", "/storage/buckets/file-ext/files/missing", { json: { name: "renamed.png" } }),
    404,
    "storage_file_not_found",
  );
  passed("file_update_name_permissions_and_extension");

  // Content-Disposition follows Response::setContentDisposition byte for byte:
  // an ASCII fallback with only the unreserved characters left encoded in
  // filename*, and `download` when nothing survives the fallback.
  response = await raw(
    "GET",
    "/storage/buckets/file-update/files/editable/download",
  );
  assert.equal(response.status, 200);
  assert.equal(
    response.headers.get("content-disposition"),
    'attachment; filename="caf_ report.html"; filename*=UTF-8\'\'caf%C3%A9%20%22report%22%5C%3B.html',
  );
  await response.arrayBuffer();

  await createBucket("file-fallback");
  response = await upload("file-fallback", "logo.png", logo, "fallback");
  assert.equal(response.status, 201);
  const fallbackName = '";\\';
  await request("PUT", "/storage/buckets/file-fallback/files/fallback", { json: { name: fallbackName } });
  response = await raw("GET", "/storage/buckets/file-fallback/files/fallback/download");
  assert.equal(response.status, 200);
  assert.equal(
    response.headers.get("content-disposition"),
    'attachment; filename="download"; filename*=UTF-8\'\'%22%3B%5C',
  );
  await response.arrayBuffer();
  passed("content_disposition_fallback_and_rawurlencode");

  // Range and conditional status codes: open ranges are clamped, malformed or
  // unsatisfiable ranges are 416, and the payload stays the plaintext.
  await createBucket("ranges");
  const payload = Buffer.from("0123456789".repeat(100));
  response = await upload("ranges", "digits.txt", payload, "digits");
  assert.equal(response.status, 201);
  response = await raw("GET", "/storage/buckets/ranges/files/digits/download", {
    headers: { range: "bytes=0-99" },
  });
  assert.equal(response.status, 206);
  assert.equal(response.headers.get("content-range"), "bytes 0-99/1000");
  assert.equal(response.headers.get("content-length"), "100");
  assert.equal((await response.arrayBuffer()).byteLength, 100);
  response = await raw("GET", "/storage/buckets/ranges/files/digits/download", {
    headers: { range: "bytes=0-" },
  });
  assert.equal(response.status, 206);
  assert.equal(response.headers.get("content-range"), "bytes 0-999/1000");
  await response.arrayBuffer();
  response = await raw("GET", "/storage/buckets/ranges/files/digits/download", {
    headers: { range: "bytes=900-5000" },
  });
  assert.equal(response.status, 206);
  assert.equal(response.headers.get("content-range"), "bytes 900-999/1000");
  assert.equal(response.headers.get("content-length"), "100");
  await response.arrayBuffer();
  for (const range of ["bytes=1000-", "bytes=500", "items=0-1", "bytes=abc-def"]) {
    response = await raw("GET", "/storage/buckets/ranges/files/digits/download", {
      headers: { range },
    });
    await expectError(response, 416, "storage_invalid_range");
  }
  passed("range_status_and_clamping");

  // Preview budget, HEIC, truncated input and explicit output errors.
  await createBucket("preview");
  const large = png(2500, 2500, 2);
  response = await upload("preview", "large.png", large, "large");
  assert.equal(response.status, 201);
  response = await raw("GET", "/storage/buckets/preview/files/large/preview?width=200&height=200&output=png");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "image/png");
  assert.equal(response.headers.get("cache-control"), "private, max-age=2592000");
  const previewBytes = Buffer.from(await response.arrayBuffer());
  assert.deepEqual(pngSize(previewBytes), [200, 200], "the 2500x2500 source fits the raised budget");

  const truncated = logo.subarray(0, logo.length - 24);
  response = await upload("preview", "truncated.png", truncated, "truncated");
  assert.equal(response.status, 201);
  response = await raw("GET", "/storage/buckets/preview/files/truncated/preview");
  const truncatedError = await expectError(response, 400, "storage_file_type_unsupported");
  assert.match(truncatedError.message, /PNG|truncated|corrupt/i);

  response = await upload("preview", "photo.heic", heic, "heic");
  assert.equal(response.status, 201, await response.text());
  response = await raw("GET", "/storage/buckets/preview/files/heic/preview");
  const heicError = await expectError(response, 400, "storage_file_type_unsupported");
  assert.match(heicError.message, /HEIC/);

  response = await upload("preview", "renamed.heic", logo, "renamed-heic");
  assert.equal(response.status, 201);
  response = await raw("GET", "/storage/buckets/preview/files/renamed-heic/preview");
  assert.equal(response.status, 200, "a decodable image with a .heic name falls back to JPEG");
  assert.equal(response.headers.get("content-type"), "image/jpeg");
  await response.arrayBuffer();

  response = await raw("GET", "/storage/buckets/preview/files/large/preview?output=heic");
  const heicOutput = await expectError(response, 400, "storage_file_type_unsupported");
  assert.match(heicOutput.message, /HEIC/);
  await expectError(
    await raw("GET", "/storage/buckets/preview/files/large/preview?output=automatic"),
    400,
    "general_argument_invalid",
  );

  await createBucket("no-transform", { transformations: false });
  response = await upload("no-transform", "logo.png", logo, "blocked-preview");
  assert.equal(response.status, 201);
  await expectError(
    await raw("GET", "/storage/buckets/no-transform/files/blocked-preview/preview", { auth: false }),
    403,
    "storage_bucket_transformations_disabled",
  );
  passed("preview_budget_heic_truncated_and_policy");

  // Compression and encryption metadata: sizeActual describes the stored
  // bytes, sizeOriginal and signature the plaintext, and the bucket trigger
  // keeps totalSize on the stored representation.
  await createBucket("gzip", { compression: "gzip", encryption: false });
  const compressible = Buffer.from("compressible storage payload\n".repeat(100));
  response = await upload("gzip", "report.txt", compressible, "gzip-file");
  assert.equal(response.status, 201);
  const gzipFile = await response.json();
  assert.equal(gzipFile.compression, "gzip");
  assert.equal(gzipFile.encryption, false);
  assert.equal(gzipFile.sizeOriginal, compressible.length);
  assert.ok(gzipFile.sizeActual < compressible.length, "gzip shrinks the stored bytes");
  assert.equal(gzipFile.signature, createHash("md5").update(compressible).digest("hex"));
  response = await raw("GET", "/storage/buckets/gzip/files/gzip-file/download");
  assert.equal(response.status, 200);
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), compressible);
  response = await raw("GET", "/storage/buckets/gzip/files/gzip-file/view", {
    headers: { range: "bytes=5-19" },
  });
  assert.equal(response.status, 206);
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), compressible.subarray(5, 20));

  await createBucket("sealed", { encryption: true });
  response = await upload("sealed", "secret.txt", compressible, "sealed-file");
  assert.equal(response.status, 201);
  const sealed = await response.json();
  assert.equal(sealed.encryption, true);
  assert.equal(sealed.sizeOriginal, compressible.length);
  assert.ok(sealed.sizeActual > compressible.length, "the envelope adds a nonce and tag per segment");
  const row = await db
    .prepare("SELECT object_key FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3")
    .bind(project, "sealed", "sealed-file")
    .first();
  const stored = Buffer.from(await (await r2.get(row.object_key)).arrayBuffer());
  assert.notDeepEqual(stored, compressible, "the R2 object is not the plaintext");
  response = await raw("GET", "/storage/buckets/sealed/files/sealed-file/download");
  assert.equal(response.status, 200);
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), compressible);
  bucket = await request("GET", "/storage/buckets/sealed");
  assert.equal(bucket.totalSize, sealed.sizeActual, "totalSize follows the stored bytes");
  passed("compression_and_encryption_metadata");

  // zstd is the documented 501. Upload refuses before a row exists, and a
  // stored zstd object (only reachable by import) is refused on read/preview.
  await createBucket("zstd", { compression: "zstd" });
  response = await upload("zstd", "logo.png", logo, "zstd-file");
  const zstdUpload = await expectError(response, 501, "general_service_unsupported");
  assert.match(zstdUpload.message, /zstd/);
  assert.equal(
    await db
      .prepare("SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND id = ?2")
      .bind(project, "zstd-file")
      .first(),
    null,
    "a refused zstd upload leaves no D1 row",
  );

  await createBucket("zstd-stored");
  const zstdObject = "fullboard/files/storage-routes-zstd";
  await r2.put(zstdObject, logo);
  const zstdRow = {
    $id: "zstd-stored-file",
    bucketId: "zstd-stored",
    $createdAt: "2026-11-25T00:00:00.000+00:00",
    $updatedAt: "2026-11-25T00:00:00.000+00:00",
    $permissions: ['read("any")'],
    name: "stored.png",
    folder: "",
    key: "stored.png",
    signature: createHash("md5").update(logo).digest("hex"),
    mimeType: "image/png",
    sizeOriginal: logo.length,
    sizeActual: logo.length,
    chunksTotal: 1,
    chunksUploaded: 1,
    compression: "zstd",
    encryption: false,
  };
  const generation = await db
    .prepare("SELECT generation FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, "zstd-stored")
    .first("generation");
  await db
    .prepare(
      `INSERT INTO platform_storage_files
         (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, response)
       VALUES (?1, ?2, ?3, ?4, ?5, 'ready', 0, ?6)`,
    )
    .bind(project, "zstd-stored", generation, zstdRow.$id, zstdObject, JSON.stringify(zstdRow))
    .run();
  for (const action of ["preview", "download", "view"]) {
    response = await raw("GET", `/storage/buckets/zstd-stored/files/zstd-stored-file/${action}`);
    const error = await expectError(response, 501, "general_service_unsupported");
    assert.match(error.message, /zstd/);
  }
  assert.deepEqual(
    await request(
      "GET",
      "/storage/buckets/zstd-stored/files?" +
        query({ method: "equal", attribute: "compression", values: ["zstd"] }),
    ),
    {
      total: 1,
      files: [await request("GET", "/storage/buckets/zstd-stored/files/zstd-stored-file")],
    },
    "the stored zstd file remains filterable and readable as metadata",
  );
  passed("zstd_refused_on_upload_read_and_preview");

  // Bucket deletion cascades the file rows and leaves the R2 key in the GC
  // ledger; the collector owns the eventual object deletion.
  await createBucket("cascade");
  response = await upload("cascade", "gone.txt", Buffer.from("gone"), "gone-file");
  assert.equal(response.status, 201);
  const cascadeRow = await db
    .prepare("SELECT object_key FROM platform_storage_files WHERE project_id = ?1 AND id = ?2")
    .bind(project, "gone-file")
    .first();
  await request("DELETE", "/storage/buckets/cascade", { status: 204 });
  await expectError(
    await raw("GET", "/storage/buckets/cascade"),
    404,
    "storage_bucket_not_found",
  );
  assert.equal(
    await db
      .prepare("SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND id = ?2")
      .bind(project, "gone-file")
      .first(),
    null,
    "deleting the bucket removes its file rows",
  );
  const garbage = await db
    .prepare("SELECT 1 AS present FROM platform_storage_gc WHERE object_key = ?1")
    .bind(cascadeRow.object_key)
    .first();
  assert.equal(garbage.present, 1, "the object key is queued for garbage collection");
  passed("bucket_delete_cascades_and_queues_gc");

  // File tokens: create, list, get, update expiry, use anonymously, then
  // revoke. The database expiry is enforced even with a live signed JWT.
  await createBucket("token-bucket", { fileSecurity: false, permissions: [] });
  response = await upload("token-bucket", "token.txt", Buffer.from("token payload"), "token-file");
  assert.equal(response.status, 201);
  const expire = new Date(Date.now() + 3_600_000).toISOString();
  let token = await request("POST", "/tokens/buckets/token-bucket/files/token-file", {
    status: 201,
    json: { expire },
  });
  assert.equal(token.resourceId, "token-bucket:token-file");
  assert.equal(token.resourceType, "files");
  assert.equal(Date.parse(token.expire), Date.parse(expire));
  assert.equal(typeof token.secret, "string");
  assert.equal(
    (await request("GET", "/tokens/buckets/token-bucket/files/token-file")).tokens.length,
    1,
  );
  const read = await request("GET", "/tokens/" + token.$id);
  assert.equal(read.secret, token.secret);
  const later = new Date(Date.now() + 7_200_000).toISOString();
  token = await request("PATCH", "/tokens/" + token.$id, { json: { expire: later } });
  assert.equal(Date.parse(token.expire), Date.parse(later));

  const tokenPath = `/storage/buckets/token-bucket/files/token-file/download?token=${encodeURIComponent(token.secret)}`;
  response = await raw("GET", tokenPath, { auth: false });
  assert.equal(response.status, 200, "a file token grants read without an API key");
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), Buffer.from("token payload"));
  response = await raw("GET", tokenPath.replace("download", "view"), { auth: false });
  assert.equal(response.status, 200, "the token also serves the view route");
  await response.arrayBuffer();

  await db
    .prepare(
      "UPDATE platform_file_tokens SET expires_at_ms = ?3, response = json_set(response, '$.expire', ?4) WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project, token.$id, Date.now() - 1_000, new Date(Date.now() - 1_000).toISOString())
    .run();
  response = await raw("GET", tokenPath, { auth: false });
  await expectError(response, 401, "user_unauthorized");
  await request("DELETE", "/tokens/" + token.$id, { status: 204 });
  await expectError(await raw("GET", "/tokens/" + token.$id), 404, "token_not_found");
  response = await raw("GET", tokenPath, { auth: false });
  await expectError(response, 401, "user_unauthorized");
  passed("file_token_create_list_update_expiry_and_revoke");

  // Remaining route-level status codes.
  await createBucket("duplicate");
  await expectError(
    await raw("POST", "/storage/buckets", { json: { bucketId: "duplicate", name: "Again" } }),
    409,
    "storage_bucket_already_exists",
  );
  await expectError(
    await raw("POST", "/storage/buckets", { json: { bucketId: "bad-id-too-long-012345678901234567890123", name: "x" } }),
    400,
    "general_argument_invalid",
  );
  await expectError(
    await raw("POST", "/storage/buckets", {
      json: { bucketId: "too-big", name: "Too big", maximumFileSize: 30_000_001 },
    }),
    400,
    "general_argument_invalid",
  );
  await expectError(await raw("GET", "/storage/buckets/empty"), 404, "storage_bucket_not_found");
  await expectError(
    await raw("GET", "/storage/buckets/id-is-really-long-id-is-really-long-id-is-really-long"),
    400,
    "general_argument_invalid",
  );
  await expectError(
    await raw("DELETE", "/storage/buckets/empty"),
    404,
    "storage_bucket_not_found",
  );
  await expectError(
    await raw("GET", "/storage/buckets/empty/files"),
    404,
    "storage_bucket_not_found",
  );
  await expectError(
    await upload("empty", "logo.png", logo, "nothing"),
    404,
    "storage_bucket_not_found",
  );

  await createBucket("limits", { maximumFileSize: 5000, allowedFileExtensions: ["png"] });
  const emptyBody = Buffer.from(
    `--boundary\r\nContent-Disposition: form-data; name="fileId"\r\n\r\nno-file\r\n--boundary--\r\n`,
  );
  await expectError(
    await raw("POST", "/storage/buckets/limits/files", {
      body: emptyBody,
      contentType: "multipart/form-data; boundary=boundary",
    }),
    400,
    "storage_file_empty",
  );
  response = await upload("limits", "empty.png", Buffer.alloc(0), "zero");
  assert.equal(response.status, 400);
  assert.equal((await response.json()).type, "storage_invalid_file_size");
  response = await upload("limits", "big.png", Buffer.alloc(6000, 7), "big");
  const big = await expectError(response, 400, "storage_invalid_file_size");
  assert.equal(big.message, "File size not allowed");
  response = await upload("limits", "logo.gif", Buffer.from("GIF89a"), "gif");
  const gif = await expectError(response, 400, "storage_file_type_unsupported");
  assert.equal(gif.message, "File extension not allowed");
  const tiny = png(2, 2, 3);
  response = await upload("limits", "tiny.png", tiny, "duplicate-file");
  if (response.status !== 201) {
    console.error("limits upload rejected", response.status, await response.clone().text());
  }
  assert.equal(response.status, 201);
  await expectError(
    await upload("limits", "tiny.png", tiny, "duplicate-file"),
    409,
    "storage_file_already_exists",
  );
  await expectError(
    await raw("GET", "/storage/buckets/limits/files/missing"),
    404,
    "storage_file_not_found",
  );
  await expectError(
    await raw("DELETE", "/storage/buckets/limits/files/missing"),
    404,
    "storage_file_not_found",
  );
  await expectError(
    await raw("GET", "/storage/buckets?" + query({ method: "cursorAfter", values: ["nope"] })),
    400,
    "general_cursor_not_found",
  );
  passed("route_status_codes_and_limits");

  response = await request("GET", "/health/anti-virus");
  assert.deepEqual(response, { status: "disabled", version: "" });
  await runtime.dispose();

  // Antivirus enabled is the second documented 501: it refuses before a D1
  // row or R2 object is written, and the health probe reports the reference's
  // server error rather than a fake scan.
  runtime = createRuntime("enabled");
  db = await runtime.getD1Database("PLATFORM");
  await createBucket("scan", { antivirus: true });
  response = await upload("scan", "logo.png", logo, "scanned");
  const antivirus = await expectError(response, 501, "general_service_unsupported");
  assert.match(antivirus.message, /antivirus/i);
  assert.equal(
    await db
      .prepare("SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND id = ?2")
      .bind(project, "scanned")
      .first(),
    null,
    "a refused antivirus upload leaves no D1 row",
  );
  await expectError(await raw("GET", "/health/anti-virus"), 500, "general_server_error");
  passed("antivirus_enabled_is_a_documented_501");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-routes-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}