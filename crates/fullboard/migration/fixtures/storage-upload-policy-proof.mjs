// Usage: node crates/fullboard/migration/fixtures/storage-upload-policy-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node storage-upload-policy-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "storage-policy";
const bucket = "policy";
const key = "standard_synthetic_storage_policy_key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-upload-policy-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "storage-policy-events" },
    queueConsumers: { "storage-policy-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-storage-policy-key",
    },
  }),
);

let db;
let r2;

function md5(bytes) {
  return createHash("md5").update(bytes).digest("hex");
}

async function request(method, path, { body, contentType, json, status = 200 } = {}) {
  const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  if (contentType) {
    headers["content-type"] = contentType;
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

let uploadSequence = 0;
async function upload(filename, bytes, { fileId, status = 201 } = {}) {
  uploadSequence += 1;
  fileId ??= "policy-file-" + uploadSequence;
  const boundary = "fullboard-storage-policy-" + uploadSequence;
  const body = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}\r\n` +
        `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  return {
    fileId,
    model: await request("POST", `/storage/buckets/${bucket}/files`, {
      body,
      contentType: `multipart/form-data; boundary=${boundary}`,
      status,
    }),
  };
}

async function row(fileId) {
  return db
    .prepare(
      "SELECT object_key, state, response FROM platform_storage_files " +
        "WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, bucket, fileId)
    .first();
}

async function object(fileId) {
  const entry = await row(fileId);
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

function consistent(fileId, value, mime) {
  const { bytes, model, contentType } = value;
  assert.equal(model["$id"], fileId);
  assert.equal(model.mimeType, mime);
  assert.equal(model.compression, "none");
  assert.equal(model.encryption, false);
  assert.equal(model.sizeOriginal, bytes.length, "sizeOriginal describes the stored bytes");
  assert.equal(model.sizeActual, bytes.length, "sizeActual describes the stored bytes");
  assert.equal(model.signature, md5(bytes), "signature describes the stored bytes");
  assert.equal(contentType, mime, "R2 metadata keeps the stored MIME type");
}

function jpegSegments(bytes) {
  assert.equal(bytes[0], 0xff);
  assert.equal(bytes[1], 0xd8);
  const segments = [];
  let offset = 2;
  while (offset < bytes.length) {
    assert.equal(bytes[offset], 0xff, "JPEG marker expected at " + offset);
    while (bytes[offset] === 0xff) {
      offset += 1;
    }
    const marker = bytes[offset];
    const start = offset - 1;
    offset += 1;
    if (marker === 0xd9) {
      segments.push({ marker, start, end: offset });
      break;
    }
    if (marker === 0xda) {
      segments.push({ marker, start, end: bytes.length, scanStart: start });
      break;
    }
    if ((marker >= 0xd0 && marker <= 0xd7) || marker === 0x01) {
      segments.push({ marker, start, end: offset });
      continue;
    }
    const length = bytes.readUInt16BE(offset);
    const end = offset + length;
    assert.ok(end <= bytes.length, "truncated JPEG segment");
    segments.push({ marker, start, end });
    offset = end;
  }
  return segments;
}

function exifOrientation(tiff) {
  const little = tiff.subarray(0, 2).toString("latin1") === "II";
  const read16 = (offset) => (little ? tiff.readUInt16LE(offset) : tiff.readUInt16BE(offset));
  const read32 = (offset) => (little ? tiff.readUInt32LE(offset) : tiff.readUInt32BE(offset));
  if (read16(2) !== 42) {
    return null;
  }
  const directory = read32(4);
  const entries = read16(directory);
  for (let index = 0; index < entries; index += 1) {
    const entry = directory + 2 + index * 12;
    if (read16(entry) === 0x0112 && read16(entry + 2) === 3 && read32(entry + 4) >= 1) {
      return read16(entry + 8);
    }
  }
  return null;
}

function pngChunks(bytes) {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  assert.ok(bytes.subarray(0, 8).equals(signature), "PNG signature");
  const chunks = [];
  let offset = 8;
  while (offset < bytes.length) {
    const length = bytes.readUInt32BE(offset);
    const end = offset + 12 + length;
    assert.ok(end <= bytes.length, "truncated PNG chunk");
    chunks.push({
      kind: bytes.subarray(offset + 4, offset + 8).toString("latin1"),
      raw: bytes.subarray(offset, end),
    });
    offset = end;
    if (chunks.at(-1).kind === "IEND") {
      break;
    }
  }
  assert.equal(offset, bytes.length, "PNG ends at IEND");
  return { signature, chunks };
}

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(project, digest, JSON.stringify(["files.read", "files.write", "buckets.read", "buckets.write"])),
  ]);
  await request("DELETE", "/storage/buckets/" + bucket, { status: 204 }).catch(() => undefined);

  await request("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId: bucket,
      name: "Upload policy proof",
      maximumFileSize: 20_000_000,
      allowedFileExtensions: [],
      stripMetadata: true,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      fileSecurity: false,
      transformations: true,
      permissions: [],
    },
  });

  const taggedJpeg = readFileSync(resolve(fixtures, "storage-policy-tagged.jpg"));
  const taggedSegments = jpegSegments(taggedJpeg);
  assert.ok(taggedSegments.some((segment) => segment.marker === 0xe1));
  assert.ok(taggedSegments.some((segment) => segment.marker === 0xed));
  const taggedScan = taggedSegments.find((segment) => segment.marker === 0xda);
  assert.ok(taggedScan);
  const jpeg = await upload("tagged.jpg", taggedJpeg, { fileId: "meta-jpeg" });
  const strippedJpeg = await object("meta-jpeg");
  consistent("meta-jpeg", strippedJpeg, "image/jpeg");
  assert.ok(strippedJpeg.bytes.length < taggedJpeg.length, "JPEG metadata made the file smaller");
  assert.equal(strippedJpeg.model.sizeOriginal, strippedJpeg.bytes.length);
  const strippedSegments = jpegSegments(strippedJpeg.bytes);
  const app1 = strippedSegments.filter((segment) => segment.marker === 0xe1);
  assert.equal(app1.length, 1, "only the orientation APP1 survives");
  assert.ok(!strippedSegments.some((segment) => segment.marker === 0xed), "APP13 is gone");
  const app1Payload = strippedJpeg.bytes.subarray(app1[0].start + 4, app1[0].end);
  assert.ok(app1Payload.subarray(0, 6).equals(Buffer.from("Exif\0\0", "latin1")));
  assert.equal(exifOrientation(app1Payload.subarray(6)), 6, "orientation is preserved");
  assert.ok(!strippedJpeg.bytes.includes(Buffer.from("iPhone 15")), "device model is gone");
  assert.ok(!strippedJpeg.bytes.includes(Buffer.from("http://ns.adobe.com/xap")), "XMP is gone");
  assert.ok(!strippedJpeg.bytes.includes(Buffer.from("GPS")), "GPS tag name is gone");
  const strippedScan = strippedSegments.find((segment) => segment.marker === 0xda);
  assert.ok(strippedScan, "stripped JPEG still has a scan");
  assert.ok(
    strippedJpeg.bytes.subarray(strippedScan.scanStart).equals(taggedJpeg.subarray(taggedScan.scanStart)),
    "JPEG pixel data is byte-identical",
  );
  assert.equal(jpeg.model.sizeOriginal, strippedJpeg.bytes.length);
  // Same bytes as the reference's ExifTool service: JFIF goes too, and the
  // Exif keeps YCbCrPositioning beside the orientation (storage-upload-policy.json).
  assert.ok(!strippedSegments.some((segment) => segment.marker === 0xe0), "JFIF APP0 is gone");
  assert.equal(strippedJpeg.bytes.length, 353);
  assert.equal(md5(strippedJpeg.bytes), "eba583150130ab9572ec38a6b8efad4e");
  passed("metadata_stripped_jpeg");

  const metadataPng = readFileSync(resolve(fixtures, "storage-policy-metadata.png"));
  const originalPng = pngChunks(metadataPng);
  assert.ok(originalPng.chunks.some((chunk) => chunk.kind === "tEXt"));
  const png = await upload("metadata.png", metadataPng, { fileId: "meta-png" });
  const strippedPng = await object("meta-png");
  consistent("meta-png", strippedPng, "image/png");
  const keptPng = pngChunks(strippedPng.bytes);
  assert.ok(!keptPng.chunks.some((chunk) => chunk.kind === "tEXt"), "tEXt is gone");
  const expectedPng = Buffer.concat([
    originalPng.signature,
    ...originalPng.chunks.filter((chunk) => chunk.kind !== "tEXt").map((chunk) => chunk.raw),
  ]);
  assert.ok(strippedPng.bytes.equals(expectedPng), "PNG chunks other than metadata are untouched");
  assert.ok(strippedPng.bytes.length < metadataPng.length, "PNG metadata made the file smaller");
  assert.equal(png.model.sizeOriginal, strippedPng.bytes.length);
  passed("metadata_stripped_png");

  const commentGif = readFileSync(resolve(fixtures, "storage-policy-comment.gif"));
  assert.ok(commentGif.includes(Buffer.from("private comment metadata")));
  await upload("comment.gif", commentGif, { fileId: "meta-gif" });
  const strippedGif = await object("meta-gif");
  consistent("meta-gif", strippedGif, "image/gif");
  assert.ok(!strippedGif.bytes.includes(Buffer.from("private comment metadata")), "GIF comment is gone");
  assert.equal(strippedGif.bytes.length, commentGif.length - 28, "only the comment extension was removed");
  assert.ok(strippedGif.bytes.includes(Buffer.from([0x2c])), "GIF image block survives");
  passed("metadata_stripped_gif");

  const metadataWebp = readFileSync(resolve(fixtures, "storage-policy-metadata.webp"));
  assert.ok(metadataWebp.includes(Buffer.from("EXIF")));
  await upload("metadata.webp", metadataWebp, { fileId: "meta-webp" });
  const strippedWebp = await object("meta-webp");
  consistent("meta-webp", strippedWebp, "image/webp");
  // The reference's ExifTool service (ghcr.io/appwrite/exiftool:0.1.1,
  // `POST /strip`) answers this file with a VP8X header carrying the EXIF bit
  // and the 100x100 canvas, an EXIF chunk that keeps only the orientation and
  // YCbCrPositioning, and the untouched VP8 frame: 3580 bytes, MD5
  // 301b518a7ae9cc581355e9551cb1a27b (storage-upload-policy.json).
  const vp8Frame = metadataWebp.subarray(46);
  assert.equal(vp8Frame.subarray(0, 4).toString("latin1"), "VP8 ");
  const webpExif = Buffer.from(
    "4d4d002a00000010457869664d657461000201120003000000010006000002130003000000010001000000000000",
    "hex",
  );
  const webpChunk = (kind, data) => {
    const header = Buffer.alloc(8);
    header.write(kind, 0, "latin1");
    header.writeUInt32LE(data.length, 4);
    return Buffer.concat([header, data, Buffer.alloc(data.length % 2)]);
  };
  const expectedWebp = Buffer.concat([
    Buffer.from("RIFF\0\0\0\0WEBP", "latin1"),
    webpChunk("VP8X", Buffer.from("08000000630000630000", "hex")),
    webpChunk("EXIF", webpExif),
    vp8Frame,
  ]);
  expectedWebp.writeUInt32LE(expectedWebp.length - 8, 4);
  assert.ok(strippedWebp.bytes.equals(expectedWebp), "WebP keeps the frame and only the reference's EXIF subset");
  assert.equal(md5(strippedWebp.bytes), "301b518a7ae9cc581355e9551cb1a27b");
  passed("metadata_stripped_webp");

  for (const [fileId, filename, magic] of [
    ["meta-heic", "photo.heic", "ftypheic"],
    ["meta-avif", "photo.avif", "ftypavif"],
    ["meta-tiff", "photo.tiff", null],
  ]) {
    const bytes = magic
      ? Buffer.concat([Buffer.from([0, 0, 0, 0x18]), Buffer.from(magic), Buffer.alloc(8)])
      : Buffer.from([0x49, 0x49, 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00]);
    const rejected = await upload(filename, bytes, { fileId, status: 501 });
    assert.equal(rejected.model.type, "general_service_unsupported");
    assert.match(rejected.model.message, /Metadata removal/);
    assert.equal(await row(fileId), null, filename + " leaves no D1 row when metadata cannot be removed");
  }
  passed("metadata_unsupported_formats_rejected");

  const hostileSvg = readFileSync(resolve(fixtures, "storage-policy-hostile.svg"));
  const sanitized = await upload("hostile.svg", hostileSvg, { fileId: "unsafe-svg" });
  const storedSvg = await object("unsafe-svg");
  consistent("unsafe-svg", storedSvg, "image/svg+xml");
  const svgText = storedSvg.bytes.toString("utf8");
  for (const forbidden of [
    "<script",
    "<style",
    "<image",
    "<a ",
    "onload",
    "onclick",
    "javascript:",
    "xlink:href",
    "example.com",
    "url(",
    "alert(",
  ]) {
    assert.ok(!svgText.includes(forbidden), "sanitized SVG dropped " + forbidden);
  }
  assert.ok(svgText.startsWith("<svg "), "sanitized SVG still has its root");
  assert.ok(svgText.includes("<rect "), "safe drawing survives");
  assert.ok(svgText.includes('fill="#FD366E"'), "safe presentation attributes survive");
  assert.ok(svgText.includes("<use/>"), "the use element survives without its external href");
  assert.equal(sanitized.model.sizeOriginal, storedSvg.bytes.length);
  assert.equal(sanitized.model.signature, md5(storedSvg.bytes));
  passed("unsafe_svg_sanitized");

  const safeSvg = readFileSync(resolve(fixtures, "storage-policy-safe.svg"));
  await upload("safe.svg", safeSvg, { fileId: "safe-svg" });
  const storedSafe = await object("safe-svg");
  consistent("safe-svg", storedSafe, "image/svg+xml");
  const safeText = storedSafe.bytes.toString("utf8");
  assert.ok(safeText.includes("<linearGradient"), "gradient survives");
  assert.ok(safeText.includes('fill="url(#g)"'), "internal paint server reference survives");
  assert.ok(safeText.includes("<path "), "path survives");
  assert.ok(safeText.includes("<title>Safe sample</title>"), "text survives and stays escaped");
  passed("safe_svg_sanitized");

  const prolog = '<?xml version="1.0"?>' + "<!--" + "x".repeat(4096) + "-->";
  const longSvg = Buffer.from(
    prolog +
      '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script>' +
      '<rect width="1" height="1" fill="#FD366E"/></svg>',
  );
  await upload("long-prolog.svg", longSvg, { fileId: "long-prolog-svg" });
  const storedLong = await object("long-prolog-svg");
  consistent("long-prolog-svg", storedLong, "image/svg+xml");
  const longText = storedLong.bytes.toString("utf8");
  assert.ok(!longText.includes("<script"), "a root after a 4 KB prolog is still sanitized");
  assert.ok(longText.includes("<rect "), "safe content after the prolog survives");
  assert.ok(!longText.includes("x".repeat(128)), "the prolog comment is dropped");
  passed("svg_full_document_scan");

  const manyAttributes = Array.from({ length: 10_000 }, (_, index) => `a${index}="x"`).join(" ");
  const oversizedSvg = Buffer.from(
    `<svg xmlns="http://www.w3.org/2000/svg" ${manyAttributes}><rect/></svg>`,
  );
  const rejectedMany = await upload("many-attributes.svg", oversizedSvg, {
    fileId: "many-attributes-svg",
    status: 400,
  });
  assert.equal(rejectedMany.model.type, "storage_invalid_file");
  assert.equal(await row("many-attributes-svg"), null, "an attribute bomb leaves no D1 row");
  passed("svg_attribute_bound");

  const doctype =
    '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>' +
    '<svg xmlns="http://www.w3.org/2000/svg"><text>&xxe;</text></svg>';
  const rejectedSvg = await upload("doctype.svg", Buffer.from(doctype), {
    fileId: "rejected-svg",
    status: 400,
  });
  assert.equal(rejectedSvg.model.type, "storage_invalid_file");
  assert.equal(await row("rejected-svg"), null, "rejected SVG leaves no D1 row");
  passed("unsafe_xml_rejected");

  // The reference keeps an image its metadata stripper cannot parse
  // (`Buckets/Files/Create.php` `stripMetadata()` catches and returns null, so
  // the uploaded bytes are stored): owner decision 4 in docs/product-decisions.md.
  const invalidPng = readFileSync(resolve(fixtures, "storage-policy-invalid.png"));
  const acceptedPng = await upload("invalid.png", invalidPng, { fileId: "invalid-png" });
  assert.equal(acceptedPng.model.sizeOriginal, invalidPng.length);
  assert.equal(acceptedPng.model.signature, md5(invalidPng));
  const storedInvalid = await object("invalid-png");
  consistent("invalid-png", storedInvalid, "image/png");
  assert.ok(storedInvalid.bytes.equals(invalidPng), "an image the stripper cannot parse is stored unchanged");
  passed("invalid_image_kept_unchanged");

  const note = Buffer.from("plain text upload policy\n");
  await upload("note.txt", note, { fileId: "plain-text" });
  const storedNote = await object("plain-text");
  consistent("plain-text", storedNote, "text/plain");
  assert.ok(storedNote.bytes.equals(note), "non-image bytes are unchanged");
  passed("plain_text_unchanged");

  const bucketRow = await db
    .prepare("SELECT response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
    .bind(project, bucket)
    .first();
  const accepted = [
    "meta-jpeg",
    "meta-png",
    "meta-gif",
    "meta-webp",
    "unsafe-svg",
    "safe-svg",
    "long-prolog-svg",
    "invalid-png",
    "plain-text",
  ];
  const expectedTotal = (
    await Promise.all(
      accepted.map(async (fileId) => {
        const value = await object(fileId);
        return value.bytes.length;
      }),
    )
  ).reduce((total, size) => total + size, 0);
  assert.equal(JSON.parse(bucketRow.response).totalSize, expectedTotal, "bucket totalSize follows sizeActual");
  const fileCount = await db
    .prepare("SELECT count(*) AS total FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2")
    .bind(project, bucket)
    .first();
  assert.equal(fileCount.total, accepted.length, "only accepted uploads are stored");
  passed("d1_r2_size_and_signature_consistency");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-upload-policy-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}