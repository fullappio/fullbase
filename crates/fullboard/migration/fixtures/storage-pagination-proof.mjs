// Usage: node crates/fullboard/migration/fixtures/storage-pagination-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node storage-pagination-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "storage-pagination";
const key = "standard_synthetic_storage_pagination_key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "storage-pagination-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "storage-pagination-events" },
    queueConsumers: { "storage-pagination-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-storage-pagination-key",
    },
  }),
);

let db;
let r2;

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

async function request(method, path, { status = 200, ...options } = {}) {
  const response = await raw(method, path, options);
  const body = Buffer.from(await response.arrayBuffer());
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${body.toString()}`);
  }
  return body.length ? JSON.parse(body.toString()) : null;
}

function query(value) {
  return new URLSearchParams({ "queries[]": JSON.stringify(value) }).toString();
}

function queries(...values) {
  return values.map(query).join("&");
}

let uploadSequence = 0;
async function upload(bucket, filename, bytes, fileId) {
  uploadSequence += 1;
  const boundary = "fullboard-storage-pagination-" + uploadSequence;
  const body = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${fileId}\r\n` +
        `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        "Content-Type: application/octet-stream\r\n\r\n",
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  return raw("POST", `/storage/buckets/${bucket}/files`, {
    body,
    contentType: `multipart/form-data; boundary=${boundary}`,
  });
}

async function createBucket(bucketId, permissions = []) {
  await request("DELETE", "/storage/buckets/" + bucketId, { status: 204 }).catch(() => undefined);
  await request("POST", "/storage/buckets", {
    status: 201,
    json: {
      bucketId,
      name: "Pagination proof " + bucketId,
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

async function setBucketSequence(id, sequence) {
  await db
    .prepare("UPDATE platform_storage_buckets SET source_sequence = ?3 WHERE project_id = ?1 AND id = ?2")
    .bind(project, id, String(sequence))
    .run();
}

async function setFileSequence(id, sequence) {
  await db
    .prepare(
      "UPDATE platform_storage_files SET source_sequence = ?4 WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, "seq-b", id, String(sequence))
    .run();
}

async function setTokenSequence(id, sequence) {
  await db
    .prepare("UPDATE platform_file_tokens SET source_sequence = ?3 WHERE project_id = ?1 AND id = ?2")
    .bind(project, id, String(sequence))
    .run();
}

const readUsers = 'read("users")';
const plaintext = Buffer.from("pagination proof payload\n");

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");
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

  await createBucket("seq-a", [readUsers]);
  await createBucket("seq-b", [readUsers]);
  await createBucket("seq-c", [readUsers]);
  await createBucket("hidden-bucket", []);
  await setBucketSequence("seq-a", 30);
  await setBucketSequence("seq-b", 10);
  await setBucketSequence("seq-c", 20);
  await setBucketSequence("hidden-bucket", 99);

  const buckets = await request("GET", "/storage/buckets?" + query({ method: "limit", values: [10] }));
  assert.deepEqual(
    buckets.buckets.map((bucket) => bucket.$id),
    ["seq-b", "seq-c", "seq-a", "hidden-bucket"],
    "bucket order follows imported source_sequence, not rowid",
  );
  const bucketBySequence = await request(
    "GET",
    "/storage/buckets?" +
      query({ method: "equal", attribute: "$sequence", values: [20] }),
  );
  assert.deepEqual(bucketBySequence.buckets.map((bucket) => bucket.$id), ["seq-c"]);
  const bucketPage = await request(
    "GET",
    "/storage/buckets?" +
      query({ method: "cursorAfter", values: ["seq-b"] }),
  );
  assert.deepEqual(
    bucketPage.buckets.map((bucket) => bucket.$id),
    ["seq-c", "seq-a", "hidden-bucket"],
    "bucket cursor uses the imported sequence boundary",
  );
  passed("bucket_imported_sequence_order_filter_and_cursor");

  const bucketLimited = await request(
    "GET",
    "/storage/buckets?" + queries({ method: "limit", values: [2] }, { method: "offset", values: [1] }),
  );
  assert.deepEqual(
    bucketLimited.buckets.map((bucket) => bucket.$id),
    ["seq-c", "seq-a"],
    "limit and offset apply after the imported sequence order",
  );
  assert.equal(bucketLimited.total, 4, "the total counts every bucket in the page source");
  const bucketWithoutTotal = await request("GET", "/storage/buckets?total=false");
  assert.equal(bucketWithoutTotal.total, 0, "total=false returns a zero count");
  assert.equal(bucketWithoutTotal.buckets.length, 4, "total=false still returns the page");
  const bucketDescending = await request(
    "GET",
    "/storage/buckets?" + query({ method: "orderDesc", values: [] }),
  );
  assert.deepEqual(
    bucketDescending.buckets.map((bucket) => bucket.$id),
    ["hidden-bucket", "seq-a", "seq-c", "seq-b"],
    "orderDesc walks the imported sequence backwards",
  );
  const bucketSearched = await request("GET", "/storage/buckets?search=seq-a");
  assert.deepEqual(bucketSearched.buckets.map((bucket) => bucket.$id), ["seq-a"]);
  const bucketSelect = await raw("GET", "/storage/buckets?" + query({ method: "select", values: ["name"] }));
  assert.equal(bucketSelect.status, 400, "the reference has no Select validator for buckets");
  assert.equal((await bucketSelect.json()).type, "general_query_invalid");
  passed("bucket_page_limit_offset_total_order_search_and_select");

  const fileLimited = await request(
    "GET",
    "/storage/buckets/seq-b/files?" + queries({ method: "limit", values: [2] }, { method: "offset", values: [1] }),
  );
  assert.deepEqual(
    fileLimited.files.map((file) => file.$id),
    ["file-c", "file-a"],
    "file limit and offset apply after the imported sequence order",
  );
  assert.equal(fileLimited.total, 3);
  const fileWithoutTotal = await request("GET", "/storage/buckets/seq-b/files?total=false");
  assert.equal(fileWithoutTotal.total, 0);
  assert.equal(fileWithoutTotal.files.length, 3);
  const fileByName = await request(
    "GET",
    "/storage/buckets/seq-b/files?" + query({ method: "equal", attribute: "mimeType", values: ["text/plain"] }),
  );
  assert.equal(fileByName.total, 3, "mimeType is a filterable file attribute");
  const fileOrdered = await request(
    "GET",
    "/storage/buckets/seq-b/files?" + query({ method: "orderDesc", attribute: "name", values: [] }),
  );
  assert.deepEqual(fileOrdered.files.map((file) => file.$id), ["file-c", "file-b", "file-a"]);
  const fileSelect = await raw("GET", "/storage/buckets/seq-b/files?" + query({ method: "select", values: ["name"] }));
  assert.equal(fileSelect.status, 400, "the reference has no Select validator for files");
  assert.equal((await fileSelect.json()).type, "general_query_invalid");
  passed("file_page_limit_offset_total_order_filter_and_select");

  for (const id of ["file-a", "file-b", "file-c"]) {
    const response = await upload("seq-b", id + ".txt", plaintext, id);
    assert.equal(response.status, 201, "file upload " + id);
  }
  await setFileSequence("file-a", 30);
  await setFileSequence("file-b", 10);
  await setFileSequence("file-c", 20);
  const files = await request("GET", "/storage/buckets/seq-b/files?" + query({ method: "limit", values: [10] }));
  assert.deepEqual(
    files.files.map((file) => file.$id),
    ["file-b", "file-c", "file-a"],
    "file order follows imported source_sequence",
  );
  const fileBySequence = await request(
    "GET",
    "/storage/buckets/seq-b/files?" +
      query({ method: "equal", attribute: "$sequence", values: [20] }),
  );
  assert.deepEqual(fileBySequence.files.map((file) => file.$id), ["file-c"]);
  const filePage = await request(
    "GET",
    "/storage/buckets/seq-b/files?" +
      query({ method: "cursorAfter", values: ["file-b"] }),
  );
  assert.deepEqual(
    filePage.files.map((file) => file.$id),
    ["file-c", "file-a"],
    "file cursor uses the imported sequence boundary",
  );
  passed("file_imported_sequence_order_filter_and_cursor");

  const tokens = [];
  for (let index = 0; index < 3; index += 1) {
    tokens.push(
      await request("POST", "/tokens/buckets/seq-b/files/file-a", {
        status: 201,
        json: {},
      }),
    );
  }
  const tokenSequences = [
    [tokens[0].$id, 30],
    [tokens[1].$id, 10],
    [tokens[2].$id, 20],
  ];
  for (const [id, sequence] of tokenSequences) {
    await setTokenSequence(id, sequence);
  }
  const tokenList = await request("GET", "/tokens/buckets/seq-b/files/file-a?" + query({ method: "limit", values: [10] }));
  assert.deepEqual(
    tokenList.tokens.map((token) => token.$id),
    [tokens[1].$id, tokens[2].$id, tokens[0].$id],
    "token order follows imported source_sequence",
  );
  assert.equal(tokenList.tokens[0].accessedAt, "");
  assert.ok(!("resourceInternalId" in tokenList.tokens[0]));
  const tokenBySequence = await request(
    "GET",
    "/tokens/buckets/seq-b/files/file-a?" +
      query({ method: "equal", attribute: "$sequence", values: [20] }),
  );
  assert.deepEqual(tokenBySequence.tokens.map((token) => token.$id), [tokens[2].$id]);
  passed("token_imported_sequence_order_filter");

  // The HTTP bucket list is keyed by an API key, which bypasses ACLs like the
  // reference application key. The role branch of the same predicate hides a
  // bucket that grants no read permission, and the hidden bucket is outside
  // the page and the total for that role.
  const source = `SELECT b.id AS id, b.rowid AS rowid, b.source_sequence AS source_sequence
                  FROM platform_storage_buckets b
                  WHERE b.project_id = ?1
                    AND (?2 = '1' OR EXISTS (
                      SELECT 1 FROM json_each(b.response, '$."$permissions"') p
                      JOIN json_each(?3) a ON a.value = p.value))`;
  const roleVisible = await db
    .prepare(source + " ORDER BY coalesce(b.source_sequence, b.rowid)")
    .bind(project, "0", JSON.stringify([readUsers]))
    .all();
  assert.deepEqual(
    roleVisible.results.map((row) => row.id),
    ["seq-b", "seq-c", "seq-a"],
    "a role without a grant on hidden-bucket does not see it",
  );
  const roleCount = await db
    .prepare(`SELECT count(*) AS total FROM (${source})`)
    .bind(project, "0", JSON.stringify([readUsers]))
    .first();
  assert.equal(roleCount.total, 3, "the filtered count excludes the hidden bucket");
  passed("hidden_bucket_permission_filter_and_total");

  // Inject a D1 failure after the R2 put. The ready update aborts, the
  // reservation is removed, the object is deleted, and a GC row remains as
  // the retry ledger if the delete were transient.
  await createBucket("orphan-bucket");
  await db.batch([
    db.prepare(
      `CREATE TRIGGER proof_fail_ready BEFORE UPDATE OF state ON platform_storage_files
       WHEN NEW.state = 'ready' AND NEW.id = 'orphan-file'
       BEGIN SELECT RAISE(ABORT, 'proof injected post-put failure'); END`,
    ),
  ]);
  const failed = await upload("orphan-bucket", "orphan.txt", plaintext, "orphan-file");
  assert.equal(failed.status, 500, "the injected ready failure surfaces as a server error");
  const row = await db
    .prepare(
      "SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3",
    )
    .bind(project, "orphan-bucket", "orphan-file")
    .first();
  assert.equal(row, null, "the failed reservation is removed");
  const garbage = await db
    .prepare("SELECT object_key, remove_after_ms FROM platform_storage_gc ORDER BY rowid DESC LIMIT 1")
    .first();
  assert.ok(garbage, "the failed upload is recorded for garbage collection");
  assert.ok(garbage.remove_after_ms > Date.now() - 60_000, "the GC ledger has a future grace deadline");
  assert.equal(await r2.get(garbage.object_key), null, "the abandoned object is gone");
  await db.prepare("DROP TRIGGER proof_fail_ready").run();
  passed("post_put_d1_failure_leaves_no_orphan");

  process.stdout.write(
    JSON.stringify({
      suite: "storage-pagination-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}