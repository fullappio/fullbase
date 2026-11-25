// Usage: node crates/fullboard/migration/fixtures/object-keys-proof.mjs <worker bundle directory> <local D1 persistence directory>
//
// Proves the R2 object-key hardening over the real worker bundle and a local
// Miniflare state: new avatar and team photo writes land under
// `{project}/avatars/...`, two projects that hold the same resource IDs resolve
// to distinct keys, a photo written under the pre-namespacing `_photos/...`
// key still reads, and deleting one project's photo removes only that
// project's object. Apply every D1 migration before running it.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { deflateSync } from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node object-keys-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const bundleEntry = resolve(bundle, "index.js");
const projectA = "keys-a";
const projectB = "keys-b";
const projectLegacy = "keys-legacy";
const projects = [projectA, projectB, projectLegacy];
const sharedUser = "same-user";
const legacyUser = "legacy-user";
const teamId = "same-team";
const sessionSecret = "keys-session-secret";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "object-keys-proof:" + scenario, status: "passed" });

/* ------------------------------------------------------------------ */
/* PNG fixtures with distinct intrinsic sizes.                        */
/* ------------------------------------------------------------------ */

const crcTable = (() => {
  const table = new Int32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let value = n;
    for (let k = 0; k < 8; k += 1) {
      value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    }
    table[n] = value;
  }
  return table;
})();

function crc32(bytes) {
  let crc = -1;
  for (const byte of bytes) {
    crc = crcTable[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ -1) >>> 0;
}

function png(width, height, [red, green, blue]) {
  const raw = Buffer.alloc(height * (1 + width * 3));
  for (let y = 0; y < height; y += 1) {
    const row = y * (1 + width * 3);
    raw[row] = 0;
    for (let x = 0; x < width; x += 1) {
      raw[row + 1 + x * 3] = red;
      raw[row + 2 + x * 3] = green;
      raw[row + 3 + x * 3] = blue;
    }
  }
  const chunk = (kind, data) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(kind, "latin1"), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(body) >>> 0);
    return Buffer.concat([length, body, crc]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(raw)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function pngSize(bytes) {
  assert.ok(
    bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])),
    "PNG signature",
  );
  return { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) };
}

const photoA = png(64, 64, [220, 40, 40]);
const photoB = png(96, 96, [40, 60, 220]);
const sameA = png(80, 80, [240, 180, 20]);
const sameB = png(112, 112, [120, 20, 180]);
const photoLegacy = png(48, 48, [40, 200, 90]);
const teamA = png(72, 72, [200, 120, 20]);
const teamB = png(88, 88, [90, 20, 200]);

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
    queueProducers: { EVENTS: "object-keys-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-object-keys-proof-key",
      _APP_OPTIONS_ABUSE: "enabled",
    },
  }),
);

let db;
let avatars;

const sessionHeader = (id, secret) => Buffer.from(JSON.stringify({ id, secret })).toString("base64");

async function request(method, path, { project = projectA, session = { id: sharedUser, secret: sessionSecret } } = {}) {
  const headers = { "x-appwrite-project": project };
  if (session) {
    headers["x-appwrite-session"] = sessionHeader(session.id, session.secret);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers });
  const bytes = Buffer.from(await response.arrayBuffer());
  return { status: response.status, headers: response.headers, bytes };
}

function multipart(filename, bytes, contentType) {
  const boundary = "fullboard-object-keys-" + Math.random().toString(16).slice(2);
  const body = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${filename}"\r\n` +
        `Content-Type: ${contentType}\r\n\r\n`,
    ),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  return { body, contentType: `multipart/form-data; boundary=${boundary}` };
}

async function upload(path, bytes, options = {}) {
  const form = multipart("photo.png", bytes, "image/png");
  const target = options.project ?? projectA;
  const session = options.session ?? { id: sharedUser, secret: sessionSecret };
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, {
    method: "PUT",
    headers: {
      "x-appwrite-project": target,
      "x-appwrite-session": sessionHeader(session.id, session.secret),
      "content-type": form.contentType,
    },
    body: form.body,
  });
  const text = await response.text();
  assert.equal(response.status, 200, `PUT ${path}: ${response.status} ${text}`);
  assert.equal(JSON.parse(text).$id, path.includes("teams/") ? teamId : sharedUser);
}

async function fetchPhoto(path, options) {
  const response = await request("GET", path, options);
  assert.equal(response.status, 200, `GET ${path}: ${response.status} ${response.bytes}`);
  return response;
}

function objectKey(project, family, id, photo) {
  return `${project}/avatars/${family}/${id}/${photo}`;
}

async function objectBytes(key) {
  const object = await avatars.get(key);
  return object ? Buffer.from(await object.arrayBuffer()) : null;
}

try {
  db = await runtime.getD1Database("PLATFORM");
  avatars = await runtime.getR2Bucket("AVATARS");

  const digest = (value) => createHash("sha256").update(value).digest("hex");
  const profile = (id) =>
    JSON.stringify({
      $id: id,
      $createdAt: stamp,
      $updatedAt: stamp,
      name: id,
      registration: stamp,
      status: true,
      labels: [],
      passwordUpdate: "",
      email: `${id}@example.com`,
      phone: "",
      emailVerification: true,
      phoneVerification: false,
      mfa: false,
      prefs: {},
      targets: [],
      accessedAt: stamp,
      impersonator: false,
    });
  const user = (project, id) =>
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) " +
          "VALUES(?,?,1,0,1,'{}',?,?)",
      )
      .bind(project, id, profile(id), `${id}@example.com`);
  const session = (project, userId) =>
    db
      .prepare(
        "INSERT OR REPLACE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) " +
          "VALUES(?,?,?,?,?,?,1,'{}')",
      )
      .bind(project, userId, `${userId}-session`, digest(sessionSecret), Date.now(), Date.now() + 3_600_000);
  const photoRow = (project, userId, photoId) =>
    db
      .prepare(
        "INSERT OR REPLACE INTO platform_user_photos(project_id,user_id,photo_id,mime_type,size,updated_at) " +
          "VALUES(?,?,?,'image/png',1,?)",
      )
      .bind(project, userId, photoId, stamp);

  const seed = [];
  for (const project of projects) {
    seed.push(db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project));
    seed.push(user(project, sharedUser));
    seed.push(session(project, sharedUser));
    seed.push(
      db
        .prepare(
          "INSERT OR IGNORE INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES(?,?,?,'{}',?,?)",
        )
        .bind(project, teamId, "Same Team", stamp, stamp),
    );
    seed.push(
      db
        .prepare(
          "INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) " +
            "VALUES(?,?,?,?,?,1,?,?,?,?)",
        )
        .bind(project, `${project}-membership`, teamId, sharedUser, JSON.stringify(["owner"]), stamp, stamp, stamp, stamp),
    );
  }
  seed.push(user(projectLegacy, legacyUser));
  seed.push(
    db
      .prepare(
        "INSERT OR REPLACE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) " +
          "VALUES(?,?,?,?,?,?,1,'{}')",
      )
      .bind(projectLegacy, legacyUser, `${legacyUser}-session`, digest(sessionSecret), Date.now(), Date.now() + 3_600_000),
  );
  await db.batch(seed);

  /* 1. New writes carry the project prefix. */
  {
    await upload("/avatars/photo", photoA, { project: projectA });
    await upload("/avatars/photo", photoB, { project: projectB });
    const rowA = await db
      .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(projectA, sharedUser)
      .first();
    const rowB = await db
      .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(projectB, sharedUser)
      .first();
    assert.ok(rowA && rowB, "both photo rows recorded");
    assert.notEqual(rowA.photo_id, rowB.photo_id, "each write generates its own photo ID");
    assert.deepEqual(await objectBytes(objectKey(projectA, "users", sharedUser, rowA.photo_id)), photoA);
    assert.deepEqual(await objectBytes(objectKey(projectB, "users", sharedUser, rowB.photo_id)), photoB);
    assert.equal(await objectBytes(objectKey(projectB, "users", sharedUser, rowA.photo_id)), null);
    assert.equal(await objectBytes(objectKey(projectA, "users", sharedUser, rowB.photo_id)), null);
    assert.equal(await objectBytes(`_photos/${sharedUser}/${rowA.photo_id}`), null, "no unprefixed user photo");
    passed("account_photo_prefix");

    await upload(`/avatars/teams/${teamId}/photo`, teamA, { project: projectA });
    await upload(`/avatars/teams/${teamId}/photo`, teamB, { project: projectB });
    const teamRowA = await db
      .prepare("SELECT photo_id FROM platform_team_photos WHERE project_id=? AND team_id=?")
      .bind(projectA, teamId)
      .first();
    const teamRowB = await db
      .prepare("SELECT photo_id FROM platform_team_photos WHERE project_id=? AND team_id=?")
      .bind(projectB, teamId)
      .first();
    assert.deepEqual(await objectBytes(objectKey(projectA, "teams", teamId, teamRowA.photo_id)), teamA);
    assert.deepEqual(await objectBytes(objectKey(projectB, "teams", teamId, teamRowB.photo_id)), teamB);
    assert.equal(await objectBytes(`_photos_teams/${teamId}/${teamRowA.photo_id}`), null, "no unprefixed team photo");
    passed("team_photo_prefix");
  }

  /* 2. Two projects with identical resource IDs resolve to distinct keys. */
  {
    await db.batch([photoRow(projectA, sharedUser, "same-photo"), photoRow(projectB, sharedUser, "same-photo")]);
    await avatars.put(objectKey(projectA, "users", sharedUser, "same-photo"), sameA);
    await avatars.put(objectKey(projectB, "users", sharedUser, "same-photo"), sameB);
    assert.notEqual(
      objectKey(projectA, "users", sharedUser, "same-photo"),
      objectKey(projectB, "users", sharedUser, "same-photo"),
    );
    const fromA = await fetchPhoto(`/avatars/photo?userId=${sharedUser}&width=0&height=0`, { project: projectA });
    const fromB = await fetchPhoto(`/avatars/photo?userId=${sharedUser}&width=0&height=0`, { project: projectB });
    assert.deepEqual(pngSize(fromA.bytes), { width: 80, height: 80 });
    assert.deepEqual(pngSize(fromB.bytes), { width: 112, height: 112 });
    passed("same_ids_distinct_keys");
  }

  /* 3. An old unprefixed key still reads. */
  {
    await db.batch([photoRow(projectLegacy, legacyUser, "legacy-photo")]);
    await avatars.put(`_photos/${legacyUser}/legacy-photo`, photoLegacy);
    assert.equal(await objectBytes(objectKey(projectLegacy, "users", legacyUser, "legacy-photo")), null);
    const legacy = await fetchPhoto(`/avatars/photo?userId=${legacyUser}&width=0&height=0`, {
      project: projectLegacy,
    });
    assert.deepEqual(pngSize(legacy.bytes), { width: 48, height: 48 });
    passed("legacy_key_reads");
  }

  /* 4. Deleting one project removes only its object. */
  {
    const deleted = await request("DELETE", "/avatars/photo", { project: projectA });
    assert.equal(deleted.status, 204);
    assert.equal(await objectBytes(objectKey(projectA, "users", sharedUser, "same-photo")), null, "project A object removed");
    assert.deepEqual(
      await objectBytes(objectKey(projectB, "users", sharedUser, "same-photo")),
      sameB,
      "project B object untouched",
    );
    const rowB = await db
      .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(projectB, sharedUser)
      .first();
    assert.equal(rowB.photo_id, "same-photo", "project B row untouched");
    const stillB = await fetchPhoto(`/avatars/photo?userId=${sharedUser}&width=0&height=0`, { project: projectB });
    assert.deepEqual(pngSize(stillB.bytes), { width: 112, height: 112 });
    const placeholder = await request("GET", "/avatars/photo?width=0&height=0", { project: projectA });
    assert.deepEqual(pngSize(placeholder.bytes), { width: 1024, height: 1024 }, "project A keeps its placeholder");
    passed("delete_isolation");

    const removed = await request("DELETE", "/avatars/photo", {
      project: projectLegacy,
      session: { id: legacyUser, secret: sessionSecret },
    });
    assert.equal(removed.status, 204);
    assert.equal(await objectBytes(`_photos/${legacyUser}/legacy-photo`), null, "the legacy object is removed");
    assert.deepEqual(await objectBytes(objectKey(projectB, "users", sharedUser, "same-photo")), sameB);
    passed("legacy_key_delete");
  }

  /* 5. Every object written by this run is project-namespaced. */
  {
    const listed = await avatars.list();
    const keys = listed.objects.map((object) => object.key);
    assert.ok(keys.length >= 6, "the run stored objects");
    for (const key of keys) {
      assert.ok(projects.some((project) => key.startsWith(project + "/")), "project prefix: " + key);
    }
    passed("all_keys_prefixed");
  }

  process.stdout.write(
    JSON.stringify({
      suite: "object-keys-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}