// Usage: node crates/fullboard/migration/fixtures/avatars-proof.mjs <worker bundle directory> <local D1 persistence directory>
//
// Exercises the avatars service over the real worker bundle: bundled artwork,
// initials, QR, remote image and favicon, screenshot generation against a fake
// browser service, the account and team photo lifecycle over R2 + D1, the
// project-scoped authorization paths (session, API key, console admin mode and
// cross-project denial), and the security controls of the public fetch routes
// (private destinations, redirects re-validated on every hop, rate limit and
// the SVG CSP). HEIC/AVIF inputs and `output=heic` return the documented 501,
// and an absent or malformed `_APP_BROWSER_HOST` is refused before any outbound
// request. Apply every D1 migration before running it.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";
import { deflateSync } from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node avatars-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
fileURLToPath(new URL(".", import.meta.url));
const bundleEntry = resolve(bundle, "index.js");
const project = "avatars-proof";
const other = "avatars-other";
const consoleProject = "console";
const orgTeam = "avatars-org";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "avatars-proof:" + scenario, status: "passed" });

/* ------------------------------------------------------------------ */
/* Outbound stand-in: pages, icons, images and the browser service.   */
/* ------------------------------------------------------------------ */

const png = (width, height, [red, green, blue] = [40, 120, 200]) => {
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
};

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

// A PNG header that declares the given size without a pixel payload: the
// worker reads the header before decoding, so this exercises the decode budget.
const hugePng = (width, height) => {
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
    chunk("IEND", Buffer.alloc(0)),
  ]);
};

function pngSize(bytes) {
  assert.ok(bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])), "PNG signature");
  assert.equal(bytes.subarray(12, 16).toString("latin1"), "IHDR");
  return { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) };
}

const privateHits = [];
let browserConfig = null;
let outboundCount = 0;
// A minimal ISO base media file: the Worker only reads the `ftyp` brands
// before deciding the format, and no HEIC/AVIF decoder is compiled in.
const isoBmff = (major, ...brands) => {
  const bytes = Buffer.alloc(16 + brands.length * 4);
  bytes.writeUInt32BE(bytes.length, 0);
  bytes.write("ftyp", 4, "latin1");
  bytes.write(major, 8, "latin1");
  brands.forEach((brand, index) => bytes.write(brand, 16 + index * 4, "latin1"));
  return bytes;
};
const heicBytes = isoBmff("heic", "mif1", "heic");
const avifBytes = isoBmff("avif", "mif1", "avif");
const icoBytes = Buffer.from([0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 68, 0, 0, 0, 22, 0, 0, 0]);
const safeSvg =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">' +
  '<rect width="16" height="16" fill="#FD366E"/>' +
  "<script>alert(1)</script>" +
  '<path d="M2 2h12v12H2z" fill="#ffffff" onclick="alert(2)"/>' +
  "</svg>";
const unsafeSvg =
  '<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">' +
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16"/></svg>';
const page = (icon) =>
  `<html><head><link rel="icon" sizes="32x32" href="${icon}"></head><body>avatars</body></html>`;
const plainPage = "<html><head><title>plain</title></head><body>avatars</body></html>";

async function outbound(request) {
  outboundCount += 1;
  const url = new URL(request.url);
  const host = url.hostname;
  if (host === "10.0.0.5" || host === "169.254.169.254" || host === "127.0.0.1" || host === "localhost") {
    privateHits.push(url.href);
    return new Response("internal", { status: 200 });
  }
  if (host === "www.gravatar.com" || host === "seccdn.libravatar.org") {
    // No Gravatar fixture: the avatar chain falls through to initials.
    return new Response("no avatar", { status: 404 });
  }
  if (host === "icons.example.com") {
    if (url.pathname === "/favicon.ico") {
      return new Response(icoBytes, { headers: { "content-type": "image/x-icon" } });
    }
    return new Response(plainPage, { headers: { "content-type": "text/html" } });
  }
  if (host === "browser.example.com") {
    assert.equal(request.method, "POST");
    assert.equal(url.pathname, "/v1/screenshots");
    browserConfig = JSON.parse(await request.text());
    if (browserConfig.url.endsWith("/browser-redirect")) {
      return new Response(null, { status: 302, headers: { location: "http://10.0.0.5/" } });
    }
    if (browserConfig.url.endsWith("/browser-error")) {
      return new Response("upstream http://10.0.0.5:9000/secret failed", { status: 500 });
    }
    if (browserConfig.url.endsWith("/browser-throw")) {
      throw new Error("connection to http://10.0.0.5:9000/secret refused");
    }
    if (browserConfig.url.endsWith("/huge.png")) {
      return new Response(hugePng(20_000, 20_000), { headers: { "content-type": "image/png" } });
    }
    if (browserConfig.url.endsWith("/heic.png")) {
      return new Response(heicBytes, { headers: { "content-type": "image/heic" } });
    }
    return new Response(png(320, 240, [10, 200, 90]), {
      headers: { "content-type": "image/png" },
    });
  }
  assert.equal(host, "site.example.com", "unexpected outbound host " + host);
  const path = url.pathname;
  if (path === "/page") {
    return new Response(page("/icon.png"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/svgpage") {
    return new Response(page("/icon.svg"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/evilpage") {
    return new Response(page("/evil.svg"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/heicpage") {
    return new Response(page("/heic.png"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/badiconpage") {
    return new Response(page("/favicon.ico"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/icon.png") {
    return new Response(png(64, 64, [200, 30, 60]), { headers: { "content-type": "image/png" } });
  }
  if (path === "/icon.svg") {
    return new Response(safeSvg, { headers: { "content-type": "image/svg+xml" } });
  }
  if (path === "/evil.svg") {
    return new Response(unsafeSvg, { headers: { "content-type": "image/svg+xml" } });
  }
  if (path === "/favicon.ico") {
    return new Response("<html>not an icon</html>", { headers: { "content-type": "text/html" } });
  }
  if (path === "/image.png") {
    return new Response(png(200, 120, [90, 40, 200]), { headers: { "content-type": "image/png" } });
  }
  if (path === "/heic.png") {
    return new Response(heicBytes, { headers: { "content-type": "image/heic" } });
  }
  if (path === "/avif.png") {
    return new Response(avifBytes, { headers: { "content-type": "image/avif" } });
  }
  if (path === "/huge.png") {
    return new Response(hugePng(20_000, 20_000), { headers: { "content-type": "image/png" } });
  }
  if (path === "/hugeiconpage") {
    return new Response(page("/huge.png"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/browser-redirect" || path === "/browser-error" || path === "/browser-throw") {
    return new Response(page("/icon.png"), { headers: { "content-type": "text/html" } });
  }
  if (path === "/redirect-private") {
    return new Response(null, { status: 302, headers: { location: "http://10.0.0.5/admin" } });
  }
  if (path === "/redirect-metadata") {
    return new Response(null, { status: 302, headers: { location: "http://169.254.169.254/latest/meta-data/" } });
  }
  if (path === "/redirect-public") {
    return new Response(null, { status: 302, headers: { location: "https://site.example.com/page" } });
  }
  if (path === "/redirect-image") {
    return new Response(null, { status: 302, headers: { location: "https://site.example.com/image.png" } });
  }
  return new Response("missing", { status: 404 });
}

const bindings = { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-avatars-proof-key", _APP_OPTIONS_ABUSE: "enabled" };
const runtimeOptions = ({ browserHost } = {}) =>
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
    queueProducers: { EVENTS: "avatars-proof-events" },
    queueConsumers: { "avatars-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    bindings: browserHost === undefined ? { ...bindings } : { ...bindings, _APP_BROWSER_HOST: browserHost },
    outboundService: outbound,
  });

const runtime = new Miniflare(runtimeOptions({ browserHost: "https://browser.example.com/v1" }));

let db;
let avatars;

const sessionHeader = (id, secret) => Buffer.from(JSON.stringify({ id, secret })).toString("base64");

async function request(method, path, { project: target = project, session, admin = false, headers = {}, body, status } = {}) {
  const all = { "x-appwrite-project": target, ...headers };
  if (session) {
    all["x-appwrite-session"] = sessionHeader(session.id, session.secret);
  }
  if (admin) {
    all["x-appwrite-mode"] = "admin";
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: all, body });
  const bytes = Buffer.from(await response.arrayBuffer());
  return { status: response.status, headers: response.headers, bytes };
}

async function json(method, path, options = {}, expected = 200) {
  const response = await request(method, path, options);
  const text = response.bytes.toString("utf8");
  const body = text ? JSON.parse(text) : null;
  assert.equal(response.status, expected, `${method} ${path}: ${response.status} ${text}`);
  return { ...response, body };
}

function multipart(filename, bytes, contentType = "application/octet-stream") {
  const boundary = "fullboard-avatars-" + Math.random().toString(16).slice(2);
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

async function upload(path, bytes, filename, options = {}, expected = 200) {
  const form = multipart(filename, bytes);
  return json("PUT", path, {
    ...options,
    body: form.body,
    headers: { ...options.headers, "content-type": form.contentType },
  }, expected);
}

try {
  db = await runtime.getD1Database("PLATFORM");
  avatars = await runtime.getR2Bucket("AVATARS");

  const digest = (value) => createHash("sha256").update(value).digest("hex");
  const stamp = "2026-01-01T00:00:00.000+00:00";
  const profile = (id, name, email) =>
    JSON.stringify({
      $id: id,
      $createdAt: stamp,
      $updatedAt: stamp,
      name,
      registration: stamp,
      status: true,
      labels: [],
      passwordUpdate: "",
      email,
      phone: "",
      emailVerification: true,
      phoneVerification: false,
      mfa: false,
      prefs: {},
      targets: [],
      accessedAt: stamp,
      impersonator: false,
    });
  const user = (projectId, id, name, email) =>
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) " +
          "VALUES(?,?,1,0,1,'{}',?,?) " +
          "ON CONFLICT(project_id,id) DO UPDATE SET account_profile=excluded.account_profile, email=excluded.email",
      )
      .bind(projectId, id, profile(id, name, email), email);
  const sessionRow = (projectId, id, secret, userId) =>
    db
      .prepare(
        "INSERT OR REPLACE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) " +
          "VALUES(?,?,?,?,?,?,1,'{}')",
      )
      .bind(projectId, userId, id, digest(secret), Date.now(), Date.now() + 3_600_000);

  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(other),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind("avatars-rate"),
    db
      .prepare(
        "UPDATE platform_projects SET project_metadata=? WHERE id=?",
      )
      .bind(JSON.stringify({ teamId: orgTeam }), project),
    user(project, "photo-user", "Photo User", "photo-user@example.com"),
    user(project, "photo-neighbor", "Photo Neighbor", "photo-neighbor@example.com"),
    user(other, "other-user", "Other User", "other-user@example.com"),
    user(consoleProject, "console-admin", "Console Admin", "console-admin@example.com"),
    sessionRow(project, "photo-session", "photo-session-secret", "photo-user"),
    sessionRow(project, "neighbor-session", "neighbor-session-secret", "photo-neighbor"),
    sessionRow(other, "other-session", "other-session-secret", "other-user"),
    sessionRow(consoleProject, "console-session", "console-session-secret", "console-admin"),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      )
      .bind(project, digest("avatars-proof-key"), JSON.stringify(["avatars.read", "avatars.write", "teams.read", "teams.write"])),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      )
      .bind(other, digest("avatars-other-key"), JSON.stringify(["avatars.read"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES(?,?,?,'{}',?,?)")
      .bind(project, "photo-team", "Photo Team", stamp, stamp),
    db
      .prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES(?,?,?,'{}',?,?)")
      .bind(project, "photo-team-two", "Photo Team Two", stamp, stamp),
    db
      .prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,prefs,created_at,updated_at) VALUES(?,?,?,'{}',?,?)")
      .bind(consoleProject, orgTeam, "Avatars Org", stamp, stamp),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) " +
          "VALUES(?,?,?,?,?,1,?,?,?,?)",
      )
      .bind(project, "photo-membership", "photo-team", "photo-user", JSON.stringify(["owner"]), stamp, stamp, stamp, stamp),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) " +
          "VALUES(?,?,?,?,?,1,?,?,?,?)",
      )
      .bind(project, "team-two-membership", "photo-team-two", "photo-neighbor", JSON.stringify(["member"]), stamp, stamp, stamp, stamp),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) " +
          "VALUES(?,?,?,?,?,1,?,?,?,?)",
      )
      .bind(consoleProject, "org-membership", orgTeam, "console-admin", JSON.stringify(["owner"]), stamp, stamp, stamp, stamp),
  ]);

  const session = { id: "photo-user", secret: "photo-session-secret" };
  const otherSession = { id: "other-user", secret: "other-session-secret" };
  const consoleSession = { id: "console-admin", secret: "console-session-secret" };
  const key = { "x-appwrite-key": "avatars-proof-key" };

  /* 1. Bundled artwork: browsers, credit cards, flags. */
  for (const [path, code] of [
    ["/avatars/browsers/ch", "browser"],
    ["/avatars/browsers/CH", "browser (case folded)"],
    ["/avatars/credit-cards/visa", "credit card"],
    ["/avatars/flags/us", "flag"],
  ]) {
    const response = await request("GET", path);
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("content-type"), "image/png");
    assert.equal(response.headers.get("cache-control"), "private, max-age=2592000");
    assert.equal(response.headers.get("x-content-type-options"), "nosniff");
    assert.deepEqual(pngSize(response.bytes), { width: 100, height: 100 });
    passed("artwork_" + code.replace(/[^a-z]/g, "_"));
  }
  const resized = await request("GET", "/avatars/flags/us?width=180&height=90");
  assert.deepEqual(pngSize(resized.bytes), { width: 180, height: 90 });
  {
    for (const path of ["/avatars/browsers/unknown", "/avatars/credit-cards/unknown", "/avatars/flags/unknown"]) {
      const missing = await request("GET", path);
      assert.equal(missing.status, 400, `${path} rejects an unknown code like the reference WhiteList`);
      assert.equal(JSON.parse(missing.bytes).type, "general_argument_invalid");
    }
    const invalid = await request("GET", "/avatars/flags/us?width=2001");
    assert.equal(invalid.status, 400);
    assert.equal(JSON.parse(invalid.bytes).type, "general_argument_invalid");
    assert.equal((await request("GET", "/avatars/flags/us?quality=101")).status, 400);
  }
  passed("artwork_parameters");

  /* 2. Initials and QR. */
  {
    const response = await request("GET", "/avatars/initials?name=W%20W&width=200&height=200&background=000000");
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("content-type"), "image/png");
    assert.equal(response.headers.get("cache-control"), "private, max-age=3888000");
    assert.deepEqual(pngSize(response.bytes), { width: 200, height: 200 });
    const handle = await request("GET", "/avatars/initials?name=%40ItzNotABug&width=100&height=100");
    const plain = await request("GET", "/avatars/initials?name=ItzNotABug&width=100&height=100");
    assert.ok(handle.bytes.equals(plain.bytes), "a handle renders like its name");
    const empty = await request("GET", "/avatars/initials?name=&width=100&height=100");
    const absent = await request("GET", "/avatars/initials?width=100&height=100");
    assert.equal(empty.status, 200, "Text(128) accepts an empty name and falls back");
    assert.ok(empty.bytes.equals(absent.bytes), "an empty name renders like an absent one");
    const natural = await request("GET", "/avatars/initials?name=W%20W&width=0&height=0");
    assert.deepEqual(pngSize(natural.bytes), { width: 500, height: 500 }, "initials default to 500 when unset");
    assert.equal((await request("GET", "/avatars/initials?background=%23fff")).status, 400, "HexColor takes no #");
    assert.equal((await request("GET", "/avatars/initials?background=FFF")).status, 200);
    assert.equal((await request("GET", "/avatars/initials?background=zzz")).status, 400);
    assert.equal((await request("GET", "/avatars/initials?width=2001")).status, 400);
    passed("initials");

    const qr = await request("GET", "/avatars/qr?text=url%3Ahttps%3A%2F%2Fappwrite.io%2F");
    assert.equal(qr.status, 200);
    assert.equal(qr.headers.get("content-type"), "image/png");
    assert.equal(qr.headers.get("cache-control"), "private, max-age=3888000");
    assert.deepEqual(pngSize(qr.bytes), { width: 400, height: 400 });
    const small = await request("GET", "/avatars/qr?text=url%3Ahttps%3A%2F%2Fappwrite.io%2F&size=200&margin=10");
    assert.deepEqual(pngSize(small.bytes), { width: 200, height: 200 });
    const download = await request("GET", "/avatars/qr?text=hello&download=1");
    assert.equal(download.headers.get("content-disposition"), 'attachment; filename="qr.png"');
    assert.equal((await request("GET", "/avatars/qr?text=hello&size=1001")).status, 400);
    assert.equal((await request("GET", "/avatars/qr?text=hello&margin=11")).status, 400);
    assert.equal((await request("GET", "/avatars/qr?text=hello&download=2")).status, 400);
    assert.equal((await request("GET", "/avatars/qr")).status, 400);
    passed("qr");
  }

  /* 3. Remote image and favicon, with the destination policy. */
  {
    const image = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/image.png") + "&width=123&height=77");
    assert.equal(image.status, 200);
    assert.equal(image.headers.get("content-type"), "image/png");
    assert.equal(image.headers.get("cache-control"), "private, max-age=2592000");
    assert.deepEqual(pngSize(image.bytes), { width: 123, height: 77 });
    const original = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/image.png") + "&width=0&height=0");
    assert.deepEqual(pngSize(original.bytes), { width: 200, height: 120 }, "0x0 keeps the source size");
    const followed = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/redirect-image"));
    assert.equal(followed.status, 200, "a public redirect is followed and re-validated");
    assert.deepEqual(pngSize(followed.bytes), { width: 400, height: 400 });
    const missing = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/robots.txt"));
    assert.equal(missing.status, 404);
    assert.equal(JSON.parse(missing.bytes).type, "avatar_image_not_found");
    const redirect = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/redirect-private"));
    assert.equal(redirect.status, 404);
    assert.equal(JSON.parse(redirect.bytes).type, "avatar_remote_url_failed");
    const huge = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/huge.png"));
    assert.equal(huge.status, 404, "an image past the decode budget is refused");
    assert.equal(JSON.parse(huge.bytes).type, "avatar_image_not_found");
    for (const [path, format] of [
      ["/heic.png", "HEIC"],
      ["/avif.png", "AVIF"],
    ]) {
      const response = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com" + path));
      assert.equal(response.status, 501, `${format} input has no decoder`);
      assert.equal(JSON.parse(response.bytes).type, "general_service_unsupported");
      assert.equal(JSON.parse(response.bytes).message, `${format} input is not available`);
    }
    passed("remote_image");
  }
  {
    const favicon = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/page"));
    assert.equal(favicon.status, 200);
    assert.equal(favicon.headers.get("content-type"), "image/png");
    assert.deepEqual(pngSize(favicon.bytes), { width: 56, height: 56 });
    const svg = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/svgpage"));
    assert.equal(svg.status, 200);
    assert.equal(svg.headers.get("content-type"), "image/svg+xml");
    assert.equal(svg.headers.get("content-security-policy"), "default-src 'none'; sandbox");
    const text = svg.bytes.toString("utf8");
    assert.ok(!text.includes("<script"), "script dropped");
    assert.ok(!text.includes("onclick"), "event handler dropped");
    assert.ok(text.includes('fill="#FD366E"'), "safe drawing survives");
    const bad = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/badiconpage"));
    assert.equal(bad.status, 404);
    assert.equal(JSON.parse(bad.bytes).type, "avatar_icon_not_found");
    const huge = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/hugeiconpage"));
    assert.equal(huge.status, 404, "a favicon past the decode budget is refused");
    assert.equal(JSON.parse(huge.bytes).type, "avatar_icon_not_found");
    const fallback = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://icons.example.com/plain"));
    assert.equal(fallback.status, 200, "a page without a link falls back to /favicon.ico");
    assert.equal(fallback.headers.get("content-type"), "image/x-icon");
    assert.ok(fallback.bytes.equals(icoBytes), "the ico bytes are served undecoded");
    const evil = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/evilpage"));
    assert.equal(evil.status, 400, "a DTD is refused, not sanitized");
    assert.equal(JSON.parse(evil.bytes).type, "avatar_svg_sanitization_failed");
    const heicIcon = await request("GET", "/avatars/favicon?url=" + encodeURIComponent("https://site.example.com/heicpage"));
    assert.equal(heicIcon.status, 501, "a HEIC icon is a capability error, not a missing icon");
    assert.equal(JSON.parse(heicIcon.bytes).type, "general_service_unsupported");
    assert.equal(JSON.parse(heicIcon.bytes).message, "HEIC input is not available");
    passed("favicon");
  }

  /* 4. Public destination policy: private, metadata and reserved addresses. */
  for (const target of [
    "http://localhost/",
    "http://appwrite/v1/health/version",
    "http://metadata.google.internal/computeMetadata/v1/",
    "http://2130706433/",
    "http://169.254.169.254/latest/meta-data/",
    "http://10.0.0.5:8080/",
    "http://192.168.1.1/",
    "http://[::ffff:127.0.0.1]/",
    "http://user:password@10.0.0.5/",
    "file:///etc/passwd",
    "gopher://10.0.0.5:6379/_INFO",
  ]) {
    for (const path of ["/avatars/image", "/avatars/favicon", "/avatars/screenshots"]) {
      const response = await request("GET", `${path}?url=${encodeURIComponent(target)}`);
      assert.equal(response.status, 400, `${path} accepts ${target}`);
      assert.equal(JSON.parse(response.bytes).type, "general_argument_invalid");
    }
  }
  assert.deepEqual(privateHits, [], "no request reached a private destination");
  passed("private_destinations");

  /* 5. Screenshots against the browser service. */
  {
    const response = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=200&height=150",
    );
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("content-type"), "image/png");
    assert.deepEqual(pngSize(response.bytes), { width: 200, height: 150 });
    assert.equal(browserConfig.allowRedirects, false, "the browser is told not to follow redirects");
    const webp = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=64&height=64&output=webp",
    );
    assert.equal(webp.status, 200);
    assert.equal(webp.headers.get("content-type"), "image/webp");
    const jpeg = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=48&height=32&output=jpeg&quality=40",
    );
    assert.equal(jpeg.status, 200);
    assert.equal(jpeg.headers.get("content-type"), "image/jpeg");
    assert.deepEqual([...jpeg.bytes.subarray(0, 3)], [0xff, 0xd8, 0xff]);
    const gif = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=32&height=32&output=gif",
    );
    assert.equal(gif.status, 200);
    assert.equal(gif.headers.get("content-type"), "image/gif");
    assert.match(gif.bytes.subarray(0, 6).toString("latin1"), /^GIF8[79]a$/);
    const avif = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=32&height=32&output=avif",
    );
    assert.equal(avif.status, 200);
    assert.equal(avif.headers.get("content-type"), "image/avif");
    assert.equal(avif.bytes.subarray(4, 8).toString("latin1"), "ftyp");
    const original = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=0&height=0",
    );
    assert.deepEqual(pngSize(original.bytes), { width: 320, height: 240 }, "0x0 keeps the browser image size");
    const heic = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&output=heic",
    );
    assert.equal(heic.status, 501);
    assert.equal(JSON.parse(heic.bytes).type, "general_service_unsupported");
    assert.equal(JSON.parse(heic.bytes).message, "HEIC output is not available");
    assert.equal(
      (
        await request(
          "GET",
          "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&output=automatic",
        )
      ).status,
      400,
      "the output WhiteList is strict",
    );
    const heicInput = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/heic.png"),
    );
    assert.equal(heicInput.status, 501, "a browser that returns HEIC is a capability error");
    assert.equal(JSON.parse(heicInput.bytes).type, "general_service_unsupported");
    assert.equal(JSON.parse(heicInput.bytes).message, "HEIC input is not available");
    assert.equal(
      (
        await request(
          "GET",
          "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&viewportWidth=0",
        )
      ).status,
      400,
    );
    assert.equal(
      (
        await request(
          "GET",
          "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&headers=" + encodeURIComponent('{"Host":"evil"}'),
        )
      ).status,
      400,
    );

    // `output=auto` follows `storage-outputs-auto`: AVIF, then WebP, then PNG.
    const negotiated = async (accept, output = "auto") =>
      request(
        "GET",
        "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page") + "&width=40&height=30&output=" + output,
        { headers: { accept } },
      );
    const autoAvif = await negotiated("image/avif,image/webp,image/*,*/*;q=0.8");
    assert.equal(autoAvif.status, 200);
    assert.equal(autoAvif.headers.get("content-type"), "image/avif");
    const vary = (autoAvif.headers.get("vary") ?? "").split(",").map((value) => value.trim());
    assert.ok(vary.includes("Accept"), "the negotiated response names Accept in Vary");
    const autoWebp = await negotiated("image/webp,*/*");
    assert.equal(autoWebp.headers.get("content-type"), "image/webp");
    const autoPng = await negotiated("image/avif;q=0,image/*,*/*");
    assert.equal(autoPng.headers.get("content-type"), "image/png");
    const explicit = await negotiated("image/avif", "webp");
    assert.equal(explicit.headers.get("content-type"), "image/webp");
    const explicitVary = (explicit.headers.get("vary") ?? "").split(",").map((value) => value.trim());
    assert.ok(!explicitVary.includes("Accept"), "an explicit output does not vary by Accept");
    passed("screenshots");

    // A redirect chain is resolved in the worker: the final public URL goes to
    // the browser, and a hop to a private address is refused.
    const redirected = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/redirect-public"),
    );
    assert.equal(redirected.status, 200);
    assert.equal(browserConfig.url, "https://site.example.com/page", "the browser receives the validated final URL");
    for (const hostile of ["/redirect-private", "/redirect-metadata"]) {
      const blocked = await request(
        "GET",
        "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com" + hostile),
      );
      assert.equal(blocked.status, 404, hostile);
      assert.equal(JSON.parse(blocked.bytes).type, "avatar_remote_url_failed");
    }
    assert.deepEqual(privateHits, [], "no redirect hop reached a private destination");

    // A redirect from the browser service itself is refused, not followed.
    const browserRedirect = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/browser-redirect"),
    );
    assert.equal(browserRedirect.status, 404);
    assert.equal(JSON.parse(browserRedirect.bytes).type, "avatar_remote_url_failed");
    assert.equal(JSON.parse(browserRedirect.bytes).message, "Screenshot generation failed: the screenshot service redirected the request.");
    // The rendered picture also goes through the decode budget.
    const huge = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/huge.png"),
    );
    assert.equal(huge.status, 404);
    assert.equal(JSON.parse(huge.bytes).type, "avatar_image_not_found");
    assert.deepEqual(privateHits, [], "the browser redirect never reached a private destination");

    // Upstream error text can name internal hosts or carry provider bodies; the
    // response keeps the reference status and a fixed category only.
    const upstream = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/browser-error"),
    );
    assert.equal(upstream.status, 404);
    assert.equal(JSON.parse(upstream.bytes).type, "avatar_remote_url_failed");
    assert.equal(JSON.parse(upstream.bytes).message, "Screenshot generation failed: the screenshot service rejected the request.");
    const upstreamText = upstream.bytes.toString("utf8");
    for (const secret of ["10.0.0.5", "9000", "secret", "http"]) {
      assert.ok(!upstreamText.includes(secret), "upstream error leaks " + secret);
    }
    const thrown = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/browser-throw"),
    );
    assert.equal(thrown.status, 404);
    assert.match(
      JSON.parse(thrown.bytes).message,
      /^Screenshot generation failed: the screenshot service (is unavailable|rejected the request)\.$/,
    );
    assert.ok(!thrown.bytes.toString("utf8").includes("10.0.0.5"), "transport error leaks the internal host");
    passed("screenshot_error_redaction");
    passed("screenshot_redirects");
  }

  /* 6. Account and team photo lifecycle over R2 + D1. */
  const logo = png(64, 64, [220, 40, 40]);
  {
    const created = await upload("/avatars/photo", logo, "logo.png", { session });
    assert.equal(created.body.$id, "photo-user");
    const row = await db
      .prepare("SELECT photo_id,mime_type,size FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(project, "photo-user")
      .first();
    assert.ok(row, "photo metadata recorded");
    assert.equal(row.mime_type, "image/png");
    assert.equal(row.size, logo.length);
    const object = await avatars.get(`${project}/avatars/users/photo-user/${row.photo_id}`);
    assert.ok(object, "photo stored in AVATARS under the project prefix");
    assert.equal(await avatars.get(`_photos/photo-user/${row.photo_id}`), null, "no unprefixed photo object");
    assert.deepEqual(Buffer.from(await object.arrayBuffer()), logo);

    const exact = await request("GET", "/avatars/photo?width=0&height=0", { session });
    assert.equal(exact.status, 200);
    assert.equal(exact.headers.get("cache-control"), "private, no-store");
    assert.deepEqual(pngSize(exact.bytes), { width: 64, height: 64 });
    const square = await request("GET", "/avatars/photo", { session });
    assert.deepEqual(pngSize(square.bytes), { width: 256, height: 256 });
    const wide = await request("GET", "/avatars/photo?width=0&height=32", { session });
    assert.deepEqual(pngSize(wide.bytes), { width: 256, height: 32 }, "a zero side falls back to 256");
    const tall = await request("GET", "/avatars/photo?width=32&height=0", { session });
    assert.deepEqual(pngSize(tall.bytes), { width: 32, height: 256 }, "a zero side falls back to 256");
    const noName = await request("GET", "/avatars/photo?name=&width=16&height=16", { session });
    assert.equal(noName.status, 200, "an empty name is absent, not invalid");
    assert.deepEqual(pngSize(noName.bytes), { width: 16, height: 16 });
    const webp = await request("GET", "/avatars/photo?output=webp", { session });
    assert.equal(webp.headers.get("content-type"), "image/webp");
    const jpeg = await request("GET", "/avatars/photo?output=jpg&quality=50", { session });
    assert.equal(jpeg.headers.get("content-type"), "image/jpeg");
    assert.deepEqual([...jpeg.bytes.subarray(0, 3)], [0xff, 0xd8, 0xff]);
    assert.equal((await request("GET", "/avatars/photo?rating=z", { session })).status, 400);
    assert.equal((await request("GET", "/avatars/photo?rating=pg", { session })).status, 200);
    const byId = await request("GET", "/avatars/photo?userId=photo-user&width=32&height=32", { session });
    assert.deepEqual(pngSize(byId.bytes), { width: 32, height: 32 });
    const byHash = await request("GET", "/avatars/photo?emailHash=" + "a".repeat(64), { session });
    assert.equal(byHash.status, 200);
    assert.deepEqual(pngSize(byHash.bytes), { width: 256, height: 256 });
    assert.equal((await request("GET", "/avatars/photo?emailHash=xyz", { session })).status, 400);
    assert.equal((await request("GET", "/avatars/photo?width=2001", { session })).status, 400);
    assert.equal((await request("GET", "/avatars/photo?output=gif", { session })).status, 400);
    passed("account_photo_upload");
  }
  {
    const event = await db
      .prepare("SELECT event,audit_event,audit_resource FROM platform_outbox WHERE project_id=? AND event=?")
      .bind(project, "users.photo-user.update.avatar")
      .first();
    assert.ok(event, "avatar update event queued");
    assert.equal(event.audit_event, "user.update");
    assert.equal(event.audit_resource, "user/photo-user");
    const text = await upload("/avatars/photo", Buffer.from("not an image"), "photo.txt", { session }, 400);
    assert.equal(text.body.type, "storage_file_type_unsupported");
    const boundary = "avatars-proof-empty";
    const emptyBody = Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="note"\r\n\r\nno file\r\n--${boundary}--\r\n`,
    );
    const empty = await json(
      "PUT",
      "/avatars/photo",
      { session, body: emptyBody, headers: { "content-type": `multipart/form-data; boundary=${boundary}` } },
      400,
    );
    assert.equal(empty.body.type, "storage_file_empty");
    const chunked = await json(
      "PUT",
      "/avatars/photo",
      { session, headers: { "content-range": "bytes 0-9/10", "content-type": "multipart/form-data; boundary=x" } },
      400,
    );
    assert.equal(chunked.body.type, "storage_invalid_content_range");
    const unauth = await upload("/avatars/photo", logo, "logo.png", {}, 401);
    assert.equal(unauth.body.type, "general_unauthorized_scope");
    passed("account_photo_validation");
  }
  {
    const created = await upload("/avatars/teams/photo-team/photo", logo, "logo.png", { session });
    assert.equal(created.body.$id, "photo-team");
    assert.equal(created.body.name, "Photo Team");
    const exact = await request("GET", "/avatars/teams/photo-team/photo?width=0&height=0", { session });
    assert.equal(exact.status, 200);
    assert.equal(exact.headers.get("cache-control"), "private, no-store");
    assert.deepEqual(pngSize(exact.bytes), { width: 64, height: 64 });
    const wide = await request("GET", "/avatars/teams/photo-team/photo?width=0&height=32", { session });
    assert.deepEqual(pngSize(wide.bytes), { width: 256, height: 32 }, "a team photo follows the same zero-side rule");
    const webp = await request("GET", "/avatars/teams/photo-team/photo?output=webp", { session });
    assert.equal(webp.headers.get("content-type"), "image/webp");
    assert.equal((await request("GET", "/avatars/teams/photo-team/photo?output=gif", { session })).status, 400);
    const neighbor = await request("GET", "/avatars/teams/photo-team/photo", {
      session: { id: "photo-neighbor", secret: "neighbor-session-secret" },
    });
    assert.equal(neighbor.status, 401, "non-members do not read the team photo");
    const outsider = await upload(
      "/avatars/teams/photo-team/photo",
      logo,
      "logo.png",
      { session: { id: "photo-neighbor", secret: "neighbor-session-secret" } },
      401,
    );
    assert.equal(outsider.body.type, "user_unauthorized");
    assert.equal((await request("GET", "/avatars/teams/missing/photo", { session })).status, 404);
    assert.equal((await upload("/avatars/teams/missing/photo", logo, "logo.png", { session }, 404)).body.type, "team_not_found");
    const teamRow = await db
      .prepare("SELECT photo_id FROM platform_team_photos WHERE project_id=? AND team_id=?")
      .bind(project, "photo-team")
      .first();
    assert.ok(
      await avatars.get(`${project}/avatars/teams/photo-team/${teamRow.photo_id}`),
      "team photo stored in AVATARS under the project prefix",
    );
    passed("team_photo");
  }

  /* 7. Project-scoped authorization: keys, admin mode, cross-project denial. */
  {
    const keyed = await request("GET", "/avatars/photo?userId=photo-user&width=16&height=16", { headers: key });
    assert.equal(keyed.status, 200, "a project key with avatars.read reads a project user photo");
    assert.deepEqual(pngSize(keyed.bytes), { width: 16, height: 16 });
    const otherKey = await request("GET", "/avatars/image?url=" + encodeURIComponent("https://site.example.com/image.png"), {
      project: other,
      headers: { "x-appwrite-key": "avatars-other-key" },
    });
    assert.equal(otherKey.status, 200, "public avatar routes stay public for any project key");
    const adminPhoto = await request("GET", "/avatars/photo?userId=photo-user&width=24&height=24", {
      session: consoleSession,
      admin: true,
    });
    assert.equal(adminPhoto.status, 200, "console admin mode reaches the project user photo");
    assert.deepEqual(pngSize(adminPhoto.bytes), { width: 24, height: 24 });
    const adminTeam = await request("GET", "/avatars/teams/photo-team/photo", { session: consoleSession, admin: true });
    assert.equal(adminTeam.status, 200, "console admin mode reaches the project team photo");
    const adminOther = await request("GET", "/avatars/photo?userId=photo-user", {
      project: other,
      session: consoleSession,
      admin: true,
    });
    assert.equal(adminOther.status, 401, "admin mode without the project membership is denied");
    assert.equal(JSON.parse(adminOther.bytes).type, "user_unauthorized");

    // A session from one project cannot act on another project, and a write is
    // never downgraded to the guest role.
    const crossWrite = await upload("/avatars/photo", logo, "logo.png", { project: other, session }, 401);
    assert.equal(crossWrite.body.type, "general_unauthorized_scope");
    const crossTeam = await request("GET", "/avatars/teams/photo-team/photo", { project: other, session });
    assert.equal(crossTeam.status, 404);
    assert.equal(JSON.parse(crossTeam.bytes).type, "team_not_found");
    const crossAdmin = await request("GET", "/avatars/teams/photo-team/photo", {
      project: other,
      session: consoleSession,
      admin: true,
    });
    assert.equal(crossAdmin.status, 401);
    passed("project_scoped_authorization");
  }

  /* 8. Deletes store the placeholder and remove the previous object. */
  {
    const before = await db
      .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(project, "photo-user")
      .first();
    const response = await request("DELETE", "/avatars/photo", { session });
    assert.equal(response.status, 204);
    assert.equal(response.headers.get("content-type"), null);
    const after = await db
      .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=? AND user_id=?")
      .bind(project, "photo-user")
      .first();
    assert.notEqual(after.photo_id, before.photo_id, "the placeholder is a new photo");
    assert.equal(
      await avatars.get(`${project}/avatars/users/photo-user/${before.photo_id}`),
      null,
      "the previous object is gone",
    );
    const placeholder = await avatars.get(`${project}/avatars/users/photo-user/${after.photo_id}`);
    assert.ok(placeholder, "the placeholder is stored");
    const fetched = await request("GET", "/avatars/photo?width=0&height=0", { session });
    assert.deepEqual(pngSize(fetched.bytes), { width: 1024, height: 1024 });
    const teamDelete = await request("DELETE", "/avatars/teams/photo-team/photo", { session });
    assert.equal(teamDelete.status, 204);
    const teamAfter = await request("GET", "/avatars/teams/photo-team/photo?width=0&height=0", { session });
    assert.deepEqual(pngSize(teamAfter.bytes), { width: 1024, height: 1024 });
    const events = await db
      .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND (event=? OR event=?)")
      .bind(project, "users.photo-user.update.avatar", "teams.photo-team.update")
      .first();
    assert.ok(events.total >= 4, "every photo change queued an event");
    passed("photo_delete");
  }

  /* 9. The historical /v1/teams/:teamId/photo alias. */
  {
    const neighbor = { id: "photo-neighbor", secret: "neighbor-session-secret" };
    const uploaded = await upload("/teams/photo-team/photo", logo, "logo.png", { session });
    assert.equal(uploaded.status, 200);
    assert.equal(uploaded.body.$id, "photo-team");
    assert.equal(uploaded.body.name, "Photo Team");

    const alias = await request("GET", "/teams/photo-team/photo?width=0&height=0", { session });
    const canonical = await request("GET", "/v1/avatars/teams/photo-team/photo?width=0&height=0", { session });
    assert.equal(alias.status, 200);
    assert.equal(alias.headers.get("cache-control"), "private, no-store");
    assert.deepEqual(pngSize(alias.bytes), { width: 64, height: 64 });
    if (!alias.bytes.equals(canonical.bytes)) {
      console.error(
        "avatar alias mismatch",
        alias.bytes.length,
        canonical.bytes.length,
        require("node:crypto").createHash("sha256").update(alias.bytes).digest("hex").slice(0, 12),
        require("node:crypto").createHash("sha256").update(canonical.bytes).digest("hex").slice(0, 12),
      );
    }
    assert.ok(alias.bytes.equals(canonical.bytes), "the alias answers like the canonical route");

    // Team membership, not the project: a member of another team is refused,
    // and a plain member cannot replace the photo.
    assert.equal((await request("GET", "/teams/photo-team-two/photo", { session })).status, 401);
    assert.equal((await upload("/teams/photo-team-two/photo", logo, "logo.png", { session }, 401)).body.type, "user_unauthorized");
    assert.equal((await upload("/teams/photo-team-two/photo", logo, "logo.png", { session: neighbor }, 401)).body.type, "user_unauthorized");
    assert.equal((await request("GET", "/teams/photo-team-two/photo", { session: neighbor })).status, 200);
    assert.equal((await request("GET", "/teams/photo-team/photo")).status, 401, "guests are denied the team scope");
    assert.equal((await request("GET", "/teams/photo-team/photo", { project: other, session })).status, 401);
    assert.equal((await request("GET", "/teams/missing/photo", { session })).status, 404);
    passed("team_photo_alias");

    const removed = await request("DELETE", "/teams/photo-team/photo", { session });
    assert.equal(removed.status, 204);
    const placeholder = await request("GET", "/v1/avatars/teams/photo-team/photo?width=0&height=0", { session });
    assert.deepEqual(pngSize(placeholder.bytes), { width: 1024, height: 1024 });
    passed("team_photo_alias_delete");
  }

  /* 10. Rate limit for the public fetch routes. */
  {
    // A rotated X-Forwarded-For does not reset the quota: only the edge
    // address (or the shared direct bucket) keys it.
    let rotated;
    for (let attempt = 1; attempt <= 61; attempt += 1) {
      rotated = await request(
        "GET",
        "/avatars/image?url=" + encodeURIComponent("https://site.example.com/image.png"),
        { project: "avatars-rate", headers: { "x-forwarded-for": "198.51.100." + attempt } },
      );
      if (attempt <= 60) {
        assert.equal(rotated.status, 200, "rotated address attempt " + attempt);
      }
    }
    assert.equal(rotated.status, 429);
    assert.equal(JSON.parse(rotated.bytes).type, "general_rate_limit_exceeded");
    passed("rate_limit_ignores_forwarded_for");
  }
  {
    let last;
    for (let attempt = 1; attempt <= 61; attempt += 1) {
      last = await request(
        "GET",
        "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page"),
        { headers: { "cf-connecting-ip": "203.0.113.9" } },
      );
      if (attempt <= 60) {
        assert.equal(last.status, 200, "attempt " + attempt + " stays inside the quota");
      }
    }
    assert.equal(last.status, 429);
    assert.equal(JSON.parse(last.bytes).type, "general_rate_limit_exceeded");
    assert.ok(Number(last.headers.get("retry-after")) >= 0);
    assert.equal(last.headers.get("x-ratelimit-limit"), "60");
    passed("rate_limit");
  }

  /* 11. Browser capability: absent or unusable configuration is answered
     before any outbound request. */
  {
    const before = outboundCount;
    await runtime.setOptions(runtimeOptions({ browserHost: "" }));
    const missing = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page"),
      { headers: { "cf-connecting-ip": "198.51.100.77" } },
    );
    assert.equal(missing.status, 404);
    assert.equal(JSON.parse(missing.bytes).type, "avatar_remote_url_failed");
    assert.equal(
      JSON.parse(missing.bytes).message,
      "Screenshot generation failed: no browser service is configured (_APP_BROWSER_HOST).",
    );
    assert.equal(outboundCount, before, "an unconfigured browser is detected before the target is fetched");
    passed("screenshot_capability_missing");

    await runtime.setOptions(runtimeOptions({ browserHost: "browser.example.com/v1" }));
    const invalidHost = await request(
      "GET",
      "/avatars/screenshots?url=" + encodeURIComponent("https://site.example.com/page"),
      { headers: { "cf-connecting-ip": "198.51.100.78" } },
    );
    assert.equal(invalidHost.status, 501);
    assert.equal(JSON.parse(invalidHost.bytes).type, "general_service_unsupported");
    assert.match(JSON.parse(invalidHost.bytes).message, /_APP_BROWSER_HOST must be an absolute http\(s\) URL/);
    assert.equal(outboundCount, before, "an unusable browser URL is detected before the target is fetched");
    passed("screenshot_capability_invalid");
  }

  process.stdout.write(
    JSON.stringify({
      suite: "avatars-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}