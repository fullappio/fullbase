// Static site serving proof.
//
// Exercises the Worker's custom-domain, subdomain and preview-URL serving
// against a real Miniflare D1 + R2 state: index and clean-URL resolution,
// directory redirects, SPA fallback, the documented custom-404 fallback,
// immutable caching for hashed assets, `Content-Type`, HEAD, byte ranges,
// conditional requests, precompressed gzip/brotli pass-through,
// percent-encoding, case sensitivity, `.well-known` publication, build-internal
// withholding, path-traversal refusal, CORS/security headers, branded error
// pages (the reference error view, byte for byte), unclaimed hosts under the
// sites base domain, per-domain redirect rules, the project resource block list, preview
// internal-key exemptions, missing/deleted deployments, disabled and deleted
// sites, disabled rules and cross-project isolation with identical
// project-visible identifiers.
//
// Run after building the Worker and applying the migrations in a fresh local
// state (see the RFC "campagne finale"):
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-static-sites-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-static-sites-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/static-sites-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-static-sites-state/v3
//
// The proof seeds two projects whose sites and deployments deliberately share
// the same IDs and asset-set digest. Project B must still only ever read the
// objects under its own project prefix. All R2 keys are deleted and the proof
// projects are recreated at the start, so the same persistence directory can be
// reused between runs.

import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { request as httpRequest } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { brotliCompressSync, gzipSync } from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node static-sites-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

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
    queueProducers: { EVENTS: "static-sites-proof-events" },
    queueConsumers: { "static-sites-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_CONSOLE_DOMAIN: "console.preview.test",
      _APP_DOMAIN_SITES: "sites.test",
      _APP_OPENSSL_KEY_V1: "synthetic-static-sites-proof-key",
    },
  }),
);

const db = await runtime.getD1Database("PLATFORM");
const sites = await runtime.getR2Bucket("SITES");
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "static-sites-proof:" + scenario, status: "passed" });

const projectA = "static-proof-a";
const projectB = "static-proof-b";
const projects = [projectA, projectB];
const signingKey = "synthetic-static-sites-proof-key";
const projectMetadata = {
  [projectA]: { sourceSequence: "271", blocks: [] },
  [projectB]: { sourceSequence: "272", blocks: [] },
};
const platformHosts = {
  [projectA]: ["platform-static.test"],
  [projectB]: [],
};
// One digest for every asset set: project, site and deployment IDs plus the
// digest are all identical in A and B, so only the project-scoped R2 prefix can
// keep the two tenants apart.
const digest = "0123456789abcdef".repeat(4);
const modifiedAt = 1_767_225_600; // Thu, 01 Jan 2026 00:00:00 GMT
const lastModified = "Thu, 01 Jan 2026 00:00:00 GMT";
const cacheControl = "public, max-age=0, must-revalidate";
const cdnCacheControl = "no-store";
const immutableCache = "public, max-age=31536000, immutable";
const html = "text/html; charset=utf-8";
// `Response::html()`, which the reference error handler answers a router error
// with (app/controllers/general.php:1590).
const errorHtml = "text/html; charset=UTF-8";
const text = "text/plain; charset=utf-8";
const javascript = "text/javascript; charset=utf-8";
// The bytes on the wire, without the client-side decoding `dispatchFetch`
// (undici) applies to an encoded body. A precompressed variant must leave as
// stored: the Worker sends it with `encodeBody: "manual"`, otherwise the
// runtime compresses it a second time.
async function wire(host, path, headers = {}) {
  const origin = await runtime.ready;
  return new Promise((resolveWire, reject) => {
    const outgoing = httpRequest(
      { host: origin.hostname, port: origin.port, path, method: "GET", headers: { host, ...headers } },
      (response) => {
        const chunks = [];
        response.on("data", (chunk) => chunks.push(chunk));
        response.on("end", () =>
          resolveWire({ status: response.statusCode, headers: response.headers, bytes: Buffer.concat(chunks) }),
        );
        response.on("error", reject);
      },
    );
    outgoing.on("error", reject);
    outgoing.end();
  });
}

const json = "application/json";
const binary = "application/octet-stream";

const block = Buffer.from("0123456789abcdefghijklmnopqrstuv");
const secret = "A secret that must never be served";
const script = "console.log('immutable')\n";
const scriptBytes = Buffer.from(script);
const scriptBrotli = brotliCompressSync(scriptBytes);
const scriptGzip = gzipSync(scriptBytes);
const indexHtml = "<h1>A index</h1>";
const indexBrotli = brotliCompressSync(Buffer.from(indexHtml));
const indexGzip = gzipSync(Buffer.from(indexHtml));

async function cleanup() {
  projectMetadata[projectA].blocks = [];
  for (const project of projects) {
    let cursor;
    for (;;) {
      const page = await sites.list({
        prefix: `site-deployments/${project}/`,
        limit: 1000,
        ...(cursor ? { cursor } : {}),
      });
      for (const object of page.objects) {
        await sites.delete(object.key);
      }
      if (!page.truncated) {
        break;
      }
      cursor = page.cursor;
    }
    await db.prepare("DELETE FROM platform_projects WHERE id=?1").bind(project).run();
    await db
      .prepare("INSERT INTO platform_projects(id,project_metadata,platform_hosts) VALUES(?1,?2,?3)")
      .bind(project, JSON.stringify(projectMetadata[project]), JSON.stringify(platformHosts[project]))
      .run();
  }
}

async function seedSite({
  project,
  site,
  siteSequence,
  deployment,
  fallback = "",
  enabled = 1,
  status = "ready",
  files,
  directories = true,
}) {
  const parents = new Set();
  if (directories) {
    for (const file of files) {
      const parts = file.path.split("/");
      for (let index = 1; index < parts.length; index += 1) {
        parents.add(parts.slice(0, index).join("/"));
      }
    }
  }
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,execute_roles) " +
        "VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )
    .bind(project, "site", site, siteSequence, deployment, enabled, "[]")
    .run();
  await db
    .prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence," +
        "source_sequence,created_at_ms,status,adapter,fallback_file) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )
    .bind(project, deployment, "site", site, siteSequence, "972", 0, status, "static", fallback)
    .run();
  await db
    .prepare("INSERT INTO platform_site_asset_sets(project_id,deployment_id,site_id,digest,entries) VALUES(?1,?2,?3,?4,?5)")
    .bind(project, deployment, site, digest, files.length + parents.size)
    .run();
  const rows = [];
  for (const directory of parents) {
    rows.push(
      db
        .prepare(
          "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size," +
            "modified_at,content_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .bind(project, deployment, digest, directory, 1, "", 0, 0, ""),
    );
  }
  for (const file of files) {
    const bytes = Buffer.from(file.body);
    rows.push(
      db
        .prepare(
          "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size," +
            "modified_at,content_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .bind(project, deployment, digest, file.path, 0, createHash("sha256").update(bytes).digest("hex"), bytes.length, modifiedAt, file.type),
    );
    if (!file.path.startsWith("../")) {
      await sites.put(`site-deployments/${project}/${site}/${deployment}/${digest}/${file.path}`, bytes, {
        httpMetadata: { contentType: file.type },
      });
    }
  }
  await db.batch(rows);
  await db
    .prepare("INSERT INTO platform_site_publications(project_id,deployment_id,asset_set) VALUES(?1,?2,?3)")
    .bind(project, deployment, digest)
    .run();
}

async function seedRule({
  project,
  id,
  domain,
  deployment,
  site,
  trigger = "manual",
  routeEnabled = 1,
  kind = "deployment",
  target,
  status = 301,
  metadata = {},
}) {
  const document =
    kind === "redirect"
      ? JSON.stringify({
          $id: id,
          domain,
          type: "redirect",
          status: "verified",
          redirectUrl: target,
          redirectStatusCode: status,
        })
      : JSON.stringify({
          $id: id,
          domain,
          type: "deployment",
          status: "verified",
          trigger,
          deploymentId: deployment,
          deploymentResourceType: "site",
          deploymentResourceId: site,
        });
  await db
    .prepare(
      "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document) VALUES(?1,?2,?3,?4,?5,?6)",
    )
    .bind(project, id, domain, routeEnabled, JSON.stringify(metadata), document)
    .run();
}

async function request(host, path, init = {}, scheme = "http") {
  // The scenarios pin `identity` so body hashes do not depend on the client's
  // default compression; encoding tests override this explicitly.
  const headers = { "accept-encoding": "identity", ...(init.headers ?? {}) };
  const response = await runtime.dispatchFetch(`${scheme}://${host}${path}`, { redirect: "manual", ...init, headers });
  const bytes = Buffer.from(await response.arrayBuffer());
  return { status: response.status, headers: response.headers, body: bytes.toString("utf8"), bytes };
}

function header(response, name) {
  if (name.toLowerCase() !== "content-encoding") {
    return response.headers.get(name);
  }
  // Miniflare 5's dispatchFetch moves a worker's Content-Encoding to
  // MF-Content-Encoding, and its edge emulation drops it for `*` and invents it
  // for a re-encoded identity body. The worker's ETag carries the actual
  // representation suffix, which survives both rewrites.
  const etag = response.headers.get("etag") ?? "";
  if (etag.endsWith('-br"')) return "br";
  if (etag.endsWith('-gzip"')) return "gzip";
  // An ETag without a representation suffix is identity, even when the edge
  // labelled the preview-banner body as compressed because the client accepted
  // br. Only responses with no ETag fall back to the emulated header.
  if (etag !== "") return null;
  return response.headers.get("mf-content-encoding");
}

function jwt(claims) {
  const header = Buffer.from(JSON.stringify({ typ: "JWT", alg: "HS256" })).toString("base64url");
  const payload = Buffer.from(JSON.stringify(claims)).toString("base64url");
  const signature = createHmac("sha256", signingKey).update(`${header}.${payload}`).digest("base64url");
  return `${header}.${payload}.${signature}`;
}

function internalKey(overrides = {}) {
  const now = Math.floor(Date.now() / 1000);
  return (
    "ephemeral_" +
    jwt({
      purpose: "key",
      projectId: projectA,
      projectSequence: "271",
      hostname: "preview-a.test",
      deploymentId: "static-ready",
      previewAuthDisabled: true,
      bannerDisabled: true,
      deploymentStatusIgnored: true,
      runtimeEphemeral: true,
      iat: now,
      exp: now + 900,
      ...overrides,
    })
  );
}

async function setBlocks(blocks) {
  projectMetadata[projectA].blocks = blocks;
  await db
    .prepare("UPDATE platform_projects SET project_metadata=?1 WHERE id=?2")
    .bind(JSON.stringify(projectMetadata[projectA]), projectA)
    .run();
}

try {
  await cleanup();

  // Project A: a static site with a custom 404 fallback, a clean URL, a
  // directory index, a binary asset, a percent-encoded name, hashed assets with
  // precompressed siblings, a public `.well-known` file, build internals that
  // must stay private and a synthetic environment file.
  await seedSite({
    project: projectA,
    site: "static-shared",
    siteSequence: "861",
    deployment: "static-ready",
    fallback: "404.html",
    files: [
      { path: "index.html", body: indexHtml, type: html },
      { path: "index.html.br", body: indexBrotli, type: binary },
      { path: "index.html.gz", body: indexGzip, type: binary },
      { path: "guide.html", body: "<h1>Guide</h1>", type: html },
      { path: "docs/index.html", body: "<h1>Docs</h1>", type: html },
      { path: "assets/block.bin", body: block, type: binary },
      { path: "assets/Bonjour monde.txt", body: "bonjour", type: text },
      { path: "assets/secret-a.txt", body: secret, type: text },
      { path: "assets/app.js", body: script, type: javascript },
      { path: "assets/app.4f3a2b1c.js", body: scriptBytes, type: javascript },
      { path: "assets/app.4f3a2b1c.js.br", body: scriptBrotli, type: binary },
      { path: "assets/app.4f3a2b1c.js.gz", body: scriptGzip, type: binary },
      { path: ".well-known/assetlinks.json", body: "[]", type: json },
      { path: "__opr/index.js", body: "withheld", type: javascript },
      { path: ".extracted/index.js", body: "withheld", type: javascript },
      { path: "code.tar", body: "withheld", type: binary },
      { path: "code.tar.gz", body: "withheld", type: binary },
      { path: "code.sqfs", body: "withheld", type: binary },
      { path: "404.html", body: "<h1>Custom A 404</h1>", type: html },
      { path: ".env.synthetic", body: "STATIC_SECRET=never", type: text },
    ],
  });
  // Project B repeats the same site, deployment and asset-set identifiers with
  // different bytes. Only the project-scoped R2 prefix separates them.
  await seedSite({
    project: projectB,
    site: "static-shared",
    siteSequence: "871",
    deployment: "static-ready",
    files: [
      { path: "index.html", body: "<h1>B index</h1>", type: html },
      { path: "assets/block.bin", body: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", type: binary },
      // A build's own 404.html is not the reference's custom 404: only
      // `fallbackFile` selects one. This file must never replace the branded page.
      { path: "404.html", body: "<h1>B build 404</h1>", type: html },
    ],
  });
  // SPA fallback: an unknown client route is answered by index.html. The
  // leading slash is the root-relative form the reference joins under its
  // document root, so both spellings must resolve to the same file.
  await seedSite({
    project: projectA,
    site: "static-spa",
    siteSequence: "862",
    deployment: "spa-ready",
    fallback: "/index.html",
    files: [
      { path: "index.html", body: "\n<h1>SPA index</h1>\n", type: html },
      { path: "app.js", body: "console.log('spa')", type: "text/javascript" },
    ],
  });
  // A directory resolved only through `<path>/index.html`: the manifest has no
  // explicit directory row, like a hand-published asset set.
  await seedSite({
    project: projectA,
    site: "static-implicit",
    siteSequence: "863",
    deployment: "implicit-ready",
    directories: false,
    files: [{ path: "nested/index.html", body: "<h1>Implicit index</h1>", type: html }],
  });
  // A corrupt fallback path and an asset row outside the document root: neither
  // may ever be served.
  await seedSite({
    project: projectA,
    site: "static-hostile",
    siteSequence: "864",
    deployment: "hostile-ready",
    fallback: "../escape.txt",
    directories: false,
    files: [
      { path: "index.html", body: "<h1>Hostile index</h1>", type: html },
      { path: "../escape.txt", body: "escaped", type: text },
    ],
  });
  // A disabled resource still has a valid, published deployment.
  await seedSite({
    project: projectA,
    site: "static-disabled",
    siteSequence: "865",
    deployment: "disabled-ready",
    enabled: 0,
    files: [{ path: "index.html", body: "<h1>Disabled index</h1>", type: html }],
  });
  // A resource named in the project block list responds with the blocked page.
  await seedSite({
    project: projectA,
    site: "static-blocked",
    siteSequence: "866",
    deployment: "blocked-ready",
    files: [{ path: "index.html", body: "<h1>Blocked index</h1>", type: html }],
  });
  // A manual rule whose deployment is still building, with no ready active
  // deployment, keeps the branded build status page.
  await seedSite({
    project: projectA,
    site: "static-building-public",
    siteSequence: "867",
    deployment: "building-public-ready",
    status: "building",
    files: [{ path: "index.html", body: "<h1>Building site</h1>", type: html }],
  });
  // A preview rule on a building deployment: anonymous requests still hit the
  // Console preview gate, while an internal screenshot key may ignore status.
  await seedSite({
    project: projectA,
    site: "static-building-preview",
    siteSequence: "868",
    deployment: "static-building",
    status: "building",
    files: [{ path: "index.html", body: "<h1>Building preview</h1>", type: html }],
  });
  // Two resources used to prove that deleting the site, or its pinned
  // deployment, never leaves the host serving bytes.
  await seedSite({
    project: projectA,
    site: "static-deleted",
    siteSequence: "872",
    deployment: "deleted-ready",
    files: [{ path: "index.html", body: "<h1>Deleted index</h1>", type: html }],
  });
  await seedSite({
    project: projectA,
    site: "static-gone",
    siteSequence: "873",
    deployment: "gone-ready",
    files: [{ path: "index.html", body: "<h1>Gone index</h1>", type: html }],
  });

  await seedRule({
    project: projectA,
    id: "rule-static-a",
    domain: "static-a.test",
    deployment: "static-ready",
    site: "static-shared",
  });
  await seedRule({
    project: projectB,
    id: "rule-static-b",
    domain: "static-b.test",
    deployment: "static-ready",
    site: "static-shared",
  });
  await seedRule({
    project: projectA,
    id: "rule-spa-a",
    domain: "spa-a.test",
    deployment: "spa-ready",
    site: "static-spa",
  });
  await seedRule({
    project: projectA,
    id: "rule-implicit-a",
    domain: "implicit-a.test",
    deployment: "implicit-ready",
    site: "static-implicit",
  });
  await seedRule({
    project: projectA,
    id: "rule-hostile-a",
    domain: "hostile-a.test",
    deployment: "hostile-ready",
    site: "static-hostile",
  });
  await seedRule({
    project: projectA,
    id: "rule-disabled-a",
    domain: "disabled-a.test",
    deployment: "disabled-ready",
    site: "static-disabled",
  });
  await seedRule({
    project: projectA,
    id: "rule-blocked-a",
    domain: "blocked-a.test",
    deployment: "blocked-ready",
    site: "static-blocked",
  });
  await seedRule({
    project: projectA,
    id: "rule-building-a",
    domain: "building-a.test",
    deployment: "building-public-ready",
    site: "static-building-public",
  });
  await seedRule({
    project: projectA,
    id: "rule-preview-building-a",
    domain: "preview-building.test",
    deployment: "static-building",
    site: "static-building-preview",
    trigger: "deployment",
  });
  await seedRule({
    project: projectA,
    id: "rule-missing-a",
    domain: "missing-a.test",
    deployment: "static-absent",
    site: "static-shared",
  });
  // A preview rule is any deployment rule whose trigger is not "manual".
  await seedRule({
    project: projectA,
    id: "rule-preview-a",
    domain: "preview-a.test",
    deployment: "static-ready",
    site: "static-shared",
    trigger: "deployment",
  });
  // Platform hosts for branch and commit previews are plain subdomains of the
  // sites domain; resolution is the same exact rule lookup.
  await seedRule({
    project: projectA,
    id: "rule-subdomain-a",
    domain: "commit-abc123-static-proof-a.sites.test",
    deployment: "static-ready",
    site: "static-shared",
  });
  // A domain-level redirect rule is served before any site lookup.
  await seedRule({
    project: projectA,
    id: "rule-redirect-a",
    domain: "redirect-a.test",
    kind: "redirect",
    target: "https://example.test/new-home",
    status: 308,
  });
  // A disabled rule answers the reference's `rule_not_found`.
  await seedRule({
    project: projectA,
    id: "rule-route-disabled-a",
    domain: "disabled-rule-a.test",
    deployment: "static-ready",
    site: "static-shared",
    routeEnabled: 0,
  });
  await seedRule({
    project: projectA,
    id: "rule-deleted-a",
    domain: "deleted-a.test",
    deployment: "deleted-ready",
    site: "static-deleted",
    metadata: { deploymentResourceInternalId: "872", deploymentInternalId: "972" },
  });
  await seedRule({
    project: projectA,
    id: "rule-gone-a",
    domain: "gone-a.test",
    deployment: "gone-ready",
    site: "static-gone",
  });

  // Index, cache headers, validator headers and request logging.
  const root = await request("static-a.test", "/");
  assert.equal(root.status, 200);
  assert.equal(root.body, "<h1>A index</h1>");
  assert.equal(header(root, "content-type"), html);
  assert.equal(header(root, "cache-control"), cacheControl);
  assert.equal(header(root, "cdn-cache-control"), cdnCacheControl);
  assert.equal(header(root, "last-modified"), lastModified);
  assert.match(header(root, "etag"), /^"[0-9a-f]{64}"$/);
  assert.equal(header(root, "accept-ranges"), "bytes");
  assert.equal(header(root, "x-content-type-options"), "nosniff");
  assert.equal(header(root, "server"), "Appwrite");
  assert.equal(header(root, "strict-transport-security"), null);
  assert.ok(header(root, "x-appwrite-log-id"));
  const logged = await db
    .prepare("SELECT count(*) AS total FROM platform_site_logs WHERE project_id=?1 AND site_id=?2")
    .bind(projectA, "static-shared")
    .first();
  assert.ok(logged.total > 0, "the static request is recorded in the site log");
  passed("index_and_headers");

  // Hashed names are immutable for the lifetime of the deployment; unhashed
  // names and HTML keep the reference's revalidating policy.
  const hashed = await request("static-a.test", "/assets/app.4f3a2b1c.js");
  assert.equal(hashed.status, 200);
  assert.equal(hashed.body, script);
  assert.equal(header(hashed, "content-type"), javascript);
  assert.equal(header(hashed, "cache-control"), immutableCache);
  assert.equal(header(hashed, "cdn-cache-control"), immutableCache);
  assert.equal(header(hashed, "content-encoding"), null);
  assert.match(header(hashed, "vary"), /Accept-Encoding/i);
  const mutable = await request("static-a.test", "/assets/app.js");
  assert.equal(mutable.status, 200);
  assert.equal(mutable.body, script);
  assert.equal(header(mutable, "cache-control"), cacheControl);
  assert.equal(header(mutable, "cdn-cache-control"), cdnCacheControl);
  assert.equal(header(mutable, "content-encoding"), null);
  assert.doesNotMatch(header(mutable, "vary") ?? "", /Accept-Encoding/i);
  const immutablePreview = await request("preview-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "x-appwrite-key": internalKey() },
  });
  assert.equal(immutablePreview.status, 200);
  assert.equal(immutablePreview.body, script);
  assert.match(header(immutablePreview, "cache-control"), /^no-store/);
  assert.equal(header(immutablePreview, "cdn-cache-control"), "no-store");
  passed("immutable_cache_headers");

  // Baseline CORS/security headers: the rule's own host and the project's
  // registered platform hosts may be reflected; unknown origins get no ACAO.
  const siteOrigin = await request("static-a.test", "/", { headers: { origin: "http://static-a.test" } });
  assert.equal(siteOrigin.status, 200);
  assert.equal(header(siteOrigin, "access-control-allow-origin"), "http://static-a.test");
  assert.equal(header(siteOrigin, "access-control-allow-credentials"), "true");
  assert.match(header(siteOrigin, "access-control-allow-methods"), /GET/);
  assert.match(header(siteOrigin, "vary"), /Origin/i);
  const platformOrigin = await request("static-a.test", "/", {
    headers: { origin: "https://platform-static.test" },
  });
  assert.equal(header(platformOrigin, "access-control-allow-origin"), "https://platform-static.test");
  const unknownOrigin = await request("static-a.test", "/", { headers: { origin: "https://evil.test" } });
  assert.equal(unknownOrigin.status, 200);
  assert.equal(header(unknownOrigin, "access-control-allow-origin"), null);
  assert.equal(header(unknownOrigin, "server"), "Appwrite");
  const secure = await request("static-a.test", "/", {}, "https");
  assert.equal(secure.status, 200);
  assert.equal(header(secure, "strict-transport-security"), "max-age=10886400");
  assert.equal(header(secure, "server"), "Appwrite");
  const corsPreflight = await request("static-a.test", "/", {
    method: "OPTIONS",
    headers: { origin: "http://static-a.test" },
  });
  assert.equal(corsPreflight.status, 204);
  assert.equal(header(corsPreflight, "access-control-allow-origin"), "http://static-a.test");
  assert.equal(header(corsPreflight, "server"), "Appwrite");
  passed("cors_and_security_headers");

  // The directory redirect keeps the query string and uses the reference 308.
  const redirect = await request("static-a.test", "/docs?lang=fr");
  assert.equal(redirect.status, 308);
  assert.equal(header(redirect, "location"), "/docs/?lang=fr");
  assert.equal(redirect.bytes.length, 0);
  passed("directory_redirect_with_query");

  const docs = await request("static-a.test", "/docs/");
  assert.equal(docs.status, 200);
  assert.equal(docs.body, "<h1>Docs</h1>");
  passed("directory_index");

  // A directory with only `<path>/index.html` in the manifest still redirects
  // and serves its index.
  const implicitRedirect = await request("implicit-a.test", "/nested");
  assert.equal(implicitRedirect.status, 308);
  assert.equal(header(implicitRedirect, "location"), "/nested/");
  const implicit = await request("implicit-a.test", "/nested/");
  assert.equal(implicit.status, 200);
  assert.equal(implicit.body, "<h1>Implicit index</h1>");
  passed("implicit_directory_index");

  const clean = await request("static-a.test", "/guide");
  assert.equal(clean.status, 200);
  assert.equal(clean.body, "<h1>Guide</h1>");
  assert.equal(header(clean, "content-type"), html);
  passed("clean_url");

  // The reference static runtime (static-web-server `--page-fallback`) loads
  // the fallback page with its surrounding whitespace trimmed; the file itself
  // is served as stored.
  const spa = await request("spa-a.test", "/client/route");
  assert.equal(spa.status, 200);
  assert.equal(spa.body, "<h1>SPA index</h1>");
  assert.equal(header(spa, "content-length"), String(Buffer.byteLength("<h1>SPA index</h1>")));
  const spaSlash = await request("spa-a.test", "/client/route/");
  assert.equal(spaSlash.status, 200);
  assert.equal(spaSlash.body, "<h1>SPA index</h1>");
  const spaFile = await request("spa-a.test", "/index.html");
  assert.equal(spaFile.status, 200);
  assert.equal(spaFile.body, "\n<h1>SPA index</h1>\n");
  passed("spa_fallback");

  // Appwrite's custom 404 is a `fallbackFile` served by the reference with a
  // 200 status; a site without a fallback keeps the branded 404 page.
  const custom404 = await request("static-a.test", "/does-not-exist");
  assert.equal(custom404.status, 200);
  assert.equal(custom404.body, "<h1>Custom A 404</h1>");
  assert.equal(header(custom404, "content-type"), html);
  passed("custom_404_fallback");

  const branded = await request("static-b.test", "/does-not-exist");
  assert.equal(branded.status, 404);
  assert.equal(header(branded, "content-type"), html);
  assert.match(branded.body, /404 Not Found/);
  assert.doesNotMatch(branded.body, /Custom A 404/);
  assert.doesNotMatch(branded.body, /B build 404/);
  assert.equal(header(branded, "server"), "Appwrite");
  assert.equal(header(branded, "x-content-type-options"), "nosniff");
  passed("branded_404_without_fallback");

  // Percent-encoded names and the content types recorded in the manifest.
  const spaced = await request("static-a.test", "/assets/Bonjour%20monde.txt");
  assert.equal(spaced.status, 200);
  assert.equal(spaced.body, "bonjour");
  assert.equal(header(spaced, "content-type"), text);
  passed("percent_decoded_name");

  const full = await request("static-a.test", "/assets/block.bin");
  assert.equal(full.status, 200);
  assert.deepEqual(full.bytes, block);
  assert.equal(header(full, "content-type"), binary);
  const etag = header(full, "etag");
  const lastModifiedHeader = header(full, "last-modified");
  assert.equal(lastModifiedHeader, lastModified);
  passed("binary_asset");

  // Precompressed siblings are passed through byte-for-byte with the identity
  // asset's type. The identity response still advertises `Vary` so a cache
  // never hands gzip bytes to a client that did not ask for them.
  const identityScript = await request("static-a.test", "/assets/app.4f3a2b1c.js");
  const identityScriptTag = header(identityScript, "etag");
  assert.equal(identityScript.body, script);
  assert.equal(header(identityScript, "content-encoding"), null);
  assert.match(header(identityScript, "vary"), /Accept-Encoding/i);
  const brotli = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "br" },
  });
  assert.equal(brotli.status, 200);
  assert.equal(header(brotli, "content-encoding"), "br");
  assert.equal(header(brotli, "content-type"), javascript);
  // The client decodes the stored variant exactly once: a second runtime
  // compression would leave the Brotli bytes here instead of the script.
  assert.deepEqual(brotli.bytes, scriptBytes);
  const brotliWire = await wire("static-a.test", "/assets/app.4f3a2b1c.js", { "accept-encoding": "br" });
  assert.equal(brotliWire.status, 200);
  assert.equal(brotliWire.headers["content-encoding"], "br");
  assert.deepEqual(brotliWire.bytes, scriptBrotli, "the stored .br variant leaves byte-for-byte");
  assert.equal(header(brotli, "cache-control"), immutableCache);
  assert.equal(header(brotli, "accept-ranges"), null);
  assert.match(header(brotli, "vary"), /Accept-Encoding/i);
  assert.match(header(brotli, "etag"), /-br"$/);
  const gzipped = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "gzip" },
  });
  assert.equal(gzipped.status, 200);
  assert.equal(header(gzipped, "content-encoding"), "gzip");
  assert.match(header(gzipped, "etag"), /-gzip"$/);
  assert.deepEqual(gzipped.bytes, scriptBytes);
  const gzipWire = await wire("static-a.test", "/assets/app.4f3a2b1c.js", { "accept-encoding": "gzip" });
  assert.equal(gzipWire.headers["content-encoding"], "gzip");
  assert.deepEqual(gzipWire.bytes, scriptGzip, "the stored .gz variant leaves byte-for-byte");
  const gzipOnly = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "br;q=0, gzip" },
  });
  assert.equal(header(gzipOnly, "content-encoding"), "gzip");
  const wildcard = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "*" },
  });
  assert.equal(header(wildcard, "content-encoding"), "br");
  const noEncoding = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "identity" },
  });
  assert.equal(header(noEncoding, "content-encoding"), null);
  assert.equal(header(noEncoding, "etag"), identityScriptTag);
  assert.equal(noEncoding.body, script);
  // A range addresses the stored bytes; an encoded variant is whole.
  const encodedRange = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "br", range: "bytes=0-3" },
  });
  assert.equal(encodedRange.status, 200);
  assert.equal(header(encodedRange, "content-range"), null);
  assert.deepEqual(encodedRange.bytes, scriptBytes);
  const encodedHead = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    method: "HEAD",
    headers: { "accept-encoding": "br" },
  });
  assert.equal(encodedHead.status, 200);
  assert.equal(header(encodedHead, "content-encoding"), "br");
  assert.equal(encodedHead.headers.get("content-length") === null ? scriptBrotli.length : Number(encodedHead.headers.get("content-length")), scriptBrotli.length);
  assert.equal(encodedHead.bytes.length, 0);
  const encodedNotModified = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "br", "if-none-match": header(brotli, "etag") },
  });
  assert.equal(encodedNotModified.status, 304);
  assert.equal(header(encodedNotModified, "content-encoding"), "br");
  assert.equal(header(encodedNotModified, "etag"), header(brotli, "etag"));
  assert.equal(encodedNotModified.bytes.length, 0);
  const identityTagVsBrotli = await request("static-a.test", "/assets/app.4f3a2b1c.js", {
    headers: { "accept-encoding": "br", "if-none-match": identityScriptTag },
  });
  assert.equal(identityTagVsBrotli.status, 200);
  assert.equal(header(identityTagVsBrotli, "content-encoding"), "br");
  // The HTML index also has both variants; a preview banner forces the
  // identity representation because it is appended as plain bytes.
  const brotliIndex = await request("static-a.test", "/", { headers: { "accept-encoding": "br" } });
  assert.equal(brotliIndex.status, 200);
  assert.equal(header(brotliIndex, "content-encoding"), "br");
  assert.deepEqual(brotliIndex.bytes, Buffer.from(indexHtml));
  const indexWire = await wire("static-a.test", "/", { "accept-encoding": "br" });
  assert.deepEqual(indexWire.bytes, indexBrotli, "the stored index.html.br leaves byte-for-byte");
  const bannerWithVariants = await request("preview-a.test", "/", {
    headers: { "accept-encoding": "br", "x-appwrite-key": internalKey({ bannerDisabled: false }) },
  });
  assert.equal(bannerWithVariants.status, 200);
  if (header(bannerWithVariants, "content-encoding") !== null) {
    console.error("banner headers", [...bannerWithVariants.headers.entries()]);
  }
  assert.equal(header(bannerWithVariants, "content-encoding"), null);
  assert.match(bannerWithVariants.body, /A index/);
  assert.match(bannerWithVariants.body, /Preview by/);
  passed("precompressed_passthrough");

  // HEAD mirrors the GET metadata but never returns a body.
  const head = await request("static-a.test", "/assets/block.bin", { method: "HEAD" });
  assert.equal(head.status, 200);
  assert.equal(header(head, "content-length"), String(block.length));
  assert.equal(header(head, "etag"), etag);
  assert.equal(header(head, "content-type"), binary);
  assert.equal(header(head, "accept-ranges"), "bytes");
  assert.equal(head.bytes.length, 0);
  const head404 = await request("static-b.test", "/does-not-exist", { method: "HEAD" });
  assert.equal(head404.status, 404);
  assert.ok(Number(header(head404, "content-length")) > 0);
  assert.equal(head404.bytes.length, 0);
  const headRedirect = await request("static-a.test", "/docs", { method: "HEAD" });
  assert.equal(headRedirect.status, 308);
  assert.equal(header(headRedirect, "location"), "/docs/");
  passed("head");

  // Byte ranges: bounded, suffix and unsatisfiable; HEAD keeps the full length.
  const range = await request("static-a.test", "/assets/block.bin", { headers: { range: "bytes=4-8" } });
  assert.equal(range.status, 206);
  assert.equal(header(range, "content-range"), "bytes 4-8/32");
  assert.deepEqual(range.bytes, block.subarray(4, 9));
  const suffix = await request("static-a.test", "/assets/block.bin", { headers: { range: "bytes=-5" } });
  assert.equal(suffix.status, 206);
  assert.equal(header(suffix, "content-range"), "bytes 27-31/32");
  assert.deepEqual(suffix.bytes, block.subarray(27));
  const unsatisfiable = await request("static-a.test", "/assets/block.bin", { headers: { range: "bytes=100-200" } });
  assert.equal(unsatisfiable.status, 416);
  assert.equal(header(unsatisfiable, "content-range"), "bytes */32");
  assert.equal(unsatisfiable.bytes.length, 0);
  const ignored = await request("static-a.test", "/assets/block.bin", {
    headers: { range: "bytes=4-8", "if-range": '"not-the-current-tag"' },
  });
  assert.equal(ignored.status, 200);
  assert.deepEqual(ignored.bytes, block);
  const kept = await request("static-a.test", "/assets/block.bin", { headers: { range: "bytes=4-8", "if-range": etag } });
  assert.equal(kept.status, 206);
  assert.deepEqual(kept.bytes, block.subarray(4, 9));
  passed("range");

  // Conditional requests: ETag, date, and a failed strong precondition.
  const notModified = await request("static-a.test", "/assets/block.bin", { headers: { "if-none-match": etag } });
  assert.equal(notModified.status, 304);
  assert.equal(header(notModified, "etag"), etag);
  assert.equal(notModified.bytes.length, 0);
  const dateNotModified = await request("static-a.test", "/assets/block.bin", {
    headers: { "if-modified-since": lastModifiedHeader },
  });
  assert.equal(dateNotModified.status, 304);
  const preconditionFailed = await request("static-a.test", "/assets/block.bin", {
    headers: { "if-match": '"a-different-validator"' },
  });
  assert.equal(preconditionFailed.status, 412);
  passed("conditional_requests");

  // Only GET, HEAD and OPTIONS are accepted.
  const notAllowed = await request("static-a.test", "/", { method: "POST" });
  assert.equal(notAllowed.status, 405);
  assert.equal(header(notAllowed, "allow"), "GET, HEAD, OPTIONS");
  const preflight = await request("static-a.test", "/", { method: "OPTIONS" });
  assert.equal(preflight.status, 204);
  assert.equal(header(preflight, "allow"), "GET, HEAD, OPTIONS");
  passed("methods");

  // `.env*` is rewritten away at any depth, before path resolution.
  for (const path of ["/.env.synthetic", "/%2eenv.synthetic", "/assets/../.env.synthetic", "/docs/.env.synthetic"]) {
    const withheld = await request("static-a.test", path);
    assert.equal(withheld.status, 404);
    assert.doesNotMatch(withheld.body, /STATIC_SECRET/);
  }
  passed("env_withheld");

  // `.well-known` is legitimate site content; the runtime's own build archives
  // and extracted tree are never published.
  const wellKnown = await request("static-a.test", "/.well-known/assetlinks.json");
  assert.equal(wellKnown.status, 200);
  assert.equal(wellKnown.body, "[]");
  assert.equal(header(wellKnown, "content-type"), json);
  for (const path of ["/__opr/index.js", "/.extracted/index.js", "/code.tar", "/code.tar.gz", "/code.sqfs", "/code.gz"]) {
    const internal = await request("static-a.test", path);
    assert.equal(internal.status, 404);
    assert.doesNotMatch(internal.body, /withheld/);
  }
  passed("well_known_and_build_internals");

  // Traversal and separators inside a segment are rejected by the resolver, not
  // handed to the object store. The corrupt fallback path from static-hostile is
  // also refused, so its `../escape.txt` row stays unreachable.
  for (const path of [
    "/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
    "/assets/%2e%2e%2f%2e%2e%2findex.html",
    "/..%5c..%5cetc%5cpasswd",
    "/%00etc/passwd",
  ]) {
    const traversal = await request("static-a.test", path);
    assert.equal(traversal.status, 404);
    assert.match(traversal.body, /404 Not Found/);
    assert.doesNotMatch(traversal.body, /root:/);
  }
  const hostile = await request("hostile-a.test", "/does-not-exist");
  assert.equal(hostile.status, 404);
  assert.doesNotMatch(hostile.body, /escaped/);
  passed("path_traversal_refused");

  // Paths are case-sensitive and never fall back to another tenant's files.
  const caseMiss = await request("static-b.test", "/INDEX.HTML");
  assert.equal(caseMiss.status, 404);
  const wrongCase = await request("static-b.test", "/Assets/Block.bin");
  assert.equal(wrongCase.status, 404);
  // Host names are case-insensitive even though paths are not.
  const upperHost = await request("STATIC-A.TEST", "/");
  assert.equal(upperHost.status, 200);
  assert.equal(upperHost.body, "<h1>A index</h1>");
  passed("case_sensitivity");

  // Cross-project isolation despite identical site, deployment and digest.
  const bRoot = await request("static-b.test", "/");
  assert.equal(bRoot.status, 200);
  assert.equal(bRoot.body, "<h1>B index</h1>");
  assert.notEqual(header(bRoot, "etag"), header(root, "etag"));
  const bBlock = await request("static-b.test", "/assets/block.bin");
  assert.equal(bBlock.status, 200);
  assert.equal(bBlock.body, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
  assert.notDeepEqual(bBlock.bytes, block);
  for (const path of ["/assets/secret-a.txt", "/assets/Bonjour%20monde.txt"]) {
    const denied = await request("static-b.test", path);
    assert.equal(denied.status, 404);
    assert.doesNotMatch(denied.body, /A secret/);
    assert.doesNotMatch(denied.body, /bonjour/);
  }
  // The API project header never selects the tenant: the host rule does.
  const headerIgnored = await request("static-a.test", "/", { headers: { "x-appwrite-project": projectB } });
  assert.equal(headerIgnored.status, 200);
  assert.equal(headerIgnored.body, "<h1>A index</h1>");
  passed("cross_project_denial");

  // A missing deployment, a disabled resource, a blocked resource and a host
  // without a rule keep their reference status and never serve an asset.
  const missing = await request("missing-a.test", "/");
  assert.equal(missing.status, 404);
  assert.equal(header(missing, "content-type"), errorHtml);
  assert.match(missing.body, /No active deployments/);
  assert.match(missing.body, /activate a deployment to make it live/);
  assert.match(missing.body, /deployment_not_found/);
  assert.match(missing.body, /View deployments/);
  assert.match(missing.body, /projects\/static-proof-a\/sites\/static-shared/);
  assert.equal(header(missing, "server"), "Appwrite");
  assert.equal(header(missing, "x-content-type-options"), "nosniff");

  const disabled = await request("disabled-a.test", "/");
  assert.equal(disabled.status, 404);
  assert.equal(header(disabled, "content-type"), errorHtml);
  assert.match(disabled.body, /Site with the requested ID could not be found/);
  assert.match(disabled.body, /Error 404/);
  assert.match(disabled.body, /site_not_found/);
  assert.equal(header(disabled, "server"), "Appwrite");

  const building = await request("building-a.test", "/");
  assert.equal(building.status, 400);
  assert.equal(header(building, "content-type"), errorHtml);
  assert.match(building.body, /Deployment is still building/);
  assert.match(building.body, /The page will update after the build completes/);
  assert.match(building.body, /build_not_ready/);
  assert.match(building.body, /Reload/);

  // A host without a rule is the API; a path that is not a `/v1` route answers
  // the HTML error view (general.php:1574-1577), an API path the JSON model.
  const unknown = await request("nobody.test", "/not-a-route");
  assert.equal(unknown.status, 404);
  assert.equal(header(unknown, "content-type"), errorHtml);
  assert.match(unknown.body, /<span class='type'>general_route_not_found<\/span>/);
  assert.match(unknown.body, /Page not found/);
  const unknownApi = await request("nobody.test", "/v1/not-a-route");
  assert.equal(unknownApi.status, 404);
  assert.equal(JSON.parse(unknownApi.body).type, "general_route_not_found");
  passed("missing_deployment_disabled_site_and_unknown_host");

  // A platform preview subdomain resolves by the same exact rule lookup, and
  // host matching is case-insensitive. A host under the sites base domain that
  // no rule claims is not connected to anything (general.php:138-146): the
  // router answers `rule_not_found` with a call to action to the Console, the
  // HTML view off the API paths and the JSON model on them. The base domain
  // itself is refused (general.php:126-129).
  const subdomain = await request("commit-abc123-static-proof-a.sites.test", "/");
  assert.equal(subdomain.status, 200);
  assert.equal(subdomain.body, "<h1>A index</h1>");
  const subdomainUpper = await request("COMMIT-ABC123-STATIC-PROOF-A.SITES.TEST", "/");
  assert.equal(subdomainUpper.status, 200);
  assert.equal(subdomainUpper.body, "<h1>A index</h1>");
  const unknownSubdomain = await request("branch-main-static-proof-a.sites.test", "/");
  assert.equal(unknownSubdomain.status, 404);
  assert.equal(header(unknownSubdomain, "content-type"), errorHtml);
  assert.match(unknownSubdomain.body, /<span class='type'>rule_not_found<\/span>/);
  assert.match(unknownSubdomain.body, /Nothing is here yet/);
  assert.match(unknownSubdomain.body, /<a href="http:\/\/console\.preview\.test"> <button class="bordered-button"> Start with this domain <\/button> <\/a>/);
  assert.equal(header(unknownSubdomain, "location"), null);
  const unknownSubdomainApi = await request("branch-main-static-proof-a.sites.test", "/v1/health/version");
  assert.equal(unknownSubdomainApi.status, 404);
  assert.equal(JSON.parse(unknownSubdomainApi.body).type, "rule_not_found");
  const baseDomain = await request("sites.test", "/");
  assert.equal(baseDomain.status, 403);
  assert.match(baseDomain.body, /<span class='type'>general_access_forbidden<\/span>/);
  // A per-domain redirect rule short-circuits before any site lookup.
  const redirectRule = await request("redirect-a.test", "/old/path?x=1");
  assert.equal(redirectRule.status, 308);
  assert.equal(header(redirectRule, "location"), "https://example.test/new-home");
  assert.equal(header(redirectRule, "cache-control"), "private, no-store");
  // A rule with routing disabled answers `rule_not_found`, not the site.
  const routeDisabled = await request("disabled-rule-a.test", "/");
  assert.equal(routeDisabled.status, 404);
  assert.equal(header(routeDisabled, "content-type"), errorHtml);
  assert.match(routeDisabled.body, /<span class='type'>rule_not_found<\/span>/);
  passed("subdomain_redirect_and_disabled_rule");

  // Deleting the resource cascades its deployments and domain rule; the host
  // never falls back to a cached asset and reaches the API router instead,
  // whose `/` sends every host but the Console's to the Console.
  await db
    .prepare("DELETE FROM platform_compute_resources WHERE project_id=?1 AND kind='site' AND id=?2")
    .bind(projectA, "static-deleted")
    .run();
  const deletedRule = await db
    .prepare("SELECT count(*) AS total FROM platform_proxy_rules WHERE domain=?1")
    .bind("deleted-a.test")
    .first();
  assert.equal(deletedRule.total, 0);
  const deletedSite = await request("deleted-a.test", "/");
  assert.equal(deletedSite.status, 302);
  assert.equal(header(deletedSite, "location"), "http://console.preview.test/");
  assert.doesNotMatch(deletedSite.body, /Deleted index/);
  // Deleting the pinned deployment of a manual rule leaves the rule orphaned:
  // the branded deployment page replaces the asset.
  await db
    .prepare("DELETE FROM platform_compute_deployments WHERE project_id=?1 AND id=?2")
    .bind(projectA, "gone-ready")
    .run();
  const gone = await request("gone-a.test", "/");
  assert.equal(gone.status, 404);
  assert.equal(header(gone, "content-type"), errorHtml);
  assert.match(gone.body, /No active deployments/);
  assert.match(gone.body, /deployment_not_found/);
  assert.doesNotMatch(gone.body, /Gone index/);
  passed("deleted_site_and_deployment");

  // The project block list returns the branded 403 for the named site only.
  await setBlocks(["sites:static-blocked"]);
  const blocked = await request("blocked-a.test", "/");
  assert.equal(blocked.status, 403);
  assert.equal(header(blocked, "content-type"), errorHtml);
  assert.match(blocked.body, /Access to this resource is blocked/);
  assert.match(blocked.body, /Error 403/);
  assert.match(blocked.body, /general_resource_blocked/);
  assert.equal(header(blocked, "server"), "Appwrite");
  const unaffected = await request("static-a.test", "/");
  assert.equal(unaffected.status, 200);
  assert.equal(unaffected.body, "<h1>A index</h1>");
  await setBlocks(["static-blocked"]);
  const rawBlocked = await request("blocked-a.test", "/assets/none");
  assert.equal(rawBlocked.status, 403);
  assert.match(rawBlocked.body, /general_resource_blocked/);
  await setBlocks(["sites:another-site"]);
  const unblocked = await request("blocked-a.test", "/");
  assert.equal(unblocked.status, 200);
  assert.equal(unblocked.body, "<h1>Blocked index</h1>");
  await setBlocks(["sites"]);
  const serviceBlocked = await request("static-a.test", "/");
  assert.equal(serviceBlocked.status, 403);
  assert.match(serviceBlocked.body, /general_resource_blocked/);
  await setBlocks([]);
  passed("resource_block_list");

  // Preview URLs require a Console session and redirect anonymous requests to
  // the Console preview route without touching the private asset.
  // general.php router() calls Response::redirect() without a status, whose
  // default is 301 (packages/http/src/Response.php).
  const preview = await request("preview-a.test", "/assets/block.bin?keep=1");
  assert.equal(preview.status, 301);
  assert.equal(
    header(preview, "location"),
    "http://console.preview.test/auth/preview?projectId=static-proof-a&origin=http%3A%2F%2Fpreview-a.test&path=%2Fassets%2Fblock.bin%3Fkeep%3D1",
  );
  assert.match(header(preview, "cache-control"), /^no-store/);
  assert.doesNotMatch(preview.body, /0123456789/);
  const outside = await request("preview-a.test", "/_appwrite/authorize?path=%2F%2Fother.test");
  assert.equal(outside.status, 400);
  assert.equal(header(outside, "location"), null);
  assert.equal(header(outside, "set-cookie"), null);
  // `/_appwrite/authorize` is not a `/v1` route: its refusal is the HTML view.
  assert.equal(header(outside, "content-type"), errorHtml);
  assert.match(outside.body, /<h1>Path must be relative to the site root<\/h1>/);
  assert.match(outside.body, /<span class='type'>general_argument_invalid<\/span>/);
  assert.match(outside.body, /<title>Appwrite - Error<\/title>/);
  passed("preview_redirect");

  // The internal Screenshots key is bound to the rule's host and deployment.
  // It may skip preview auth, ignore deployment status and suppress the banner;
  // a key for another rule, another project or an expired key is ignored.
  const screenshotKey = internalKey();
  const authorizedPreview = await request("preview-a.test", "/", { headers: { "x-appwrite-key": screenshotKey } });
  assert.equal(authorizedPreview.status, 200);
  assert.equal(authorizedPreview.body, "<h1>A index</h1>");
  assert.doesNotMatch(authorizedPreview.body, /Preview by/);
  const authorizedAsset = await request("preview-a.test", "/assets/block.bin", {
    headers: { "x-appwrite-key": screenshotKey },
  });
  assert.equal(authorizedAsset.status, 200);
  assert.deepEqual(authorizedAsset.bytes, block);

  // An internal key with hostnameOverride may name the rule host while the
  // request arrives on an internal router host; it must be bound to that host
  // and project, and is ignored without the flag.
  const overrideKey = internalKey({ hostname: "static-a.test", hostnameOverride: true });
  const override = await request("router.test", "/guide", {
    headers: {
      "x-appwrite-hostname": "static-a.test",
      "x-appwrite-project": projectA,
      "x-appwrite-key": overrideKey,
    },
  });
  assert.equal(override.status, 200);
  assert.equal(override.body, "<h1>Guide</h1>");
  const withoutOverride = await request("router.test", "/guide", {
    headers: { "x-appwrite-hostname": "static-a.test", "x-appwrite-project": projectA },
  });
  assert.equal(withoutOverride.status, 404);
  const wrongOverrideHost = await request("router.test", "/guide", {
    headers: {
      "x-appwrite-hostname": "wrong.test",
      "x-appwrite-project": projectA,
      "x-appwrite-key": overrideKey,
    },
  });
  assert.equal(wrongOverrideHost.status, 404);
  const noHostnameOverride = internalKey({ hostname: "static-a.test", hostnameOverride: false });
  const flagless = await request("router.test", "/guide", {
    headers: {
      "x-appwrite-hostname": "static-a.test",
      "x-appwrite-project": projectA,
      "x-appwrite-key": noHostnameOverride,
    },
  });
  assert.equal(flagless.status, 404);
  const foreignOverride = internalKey({ hostname: "static-a.test", hostnameOverride: true, projectId: projectB });
  const foreign = await request("router.test", "/guide", {
    headers: {
      "x-appwrite-hostname": "static-a.test",
      "x-appwrite-project": projectA,
      "x-appwrite-key": foreignOverride,
    },
  });
  assert.equal(foreign.status, 404);

  const bannerKey = internalKey({ bannerDisabled: false });
  const bannerPreview = await request("preview-a.test", "/", { headers: { "x-appwrite-key": bannerKey } });
  assert.equal(bannerPreview.status, 200);
  assert.match(bannerPreview.body, /Preview by/);
  const authStillRequired = internalKey({ previewAuthDisabled: false });
  const authRequired = await request("preview-a.test", "/", { headers: { "x-appwrite-key": authStillRequired } });
  assert.equal(authRequired.status, 301);
  const unboundKey = internalKey({ hostname: "other-site.test" });
  const unbound = await request("preview-a.test", "/", { headers: { "x-appwrite-key": unboundKey } });
  assert.equal(unbound.status, 301);
  const wrongProjectKey = internalKey({ projectId: projectB });
  const wrongProject = await request("preview-a.test", "/", { headers: { "x-appwrite-key": wrongProjectKey } });
  assert.equal(wrongProject.status, 301);
  const now = Math.floor(Date.now() / 1000);
  const expiredKey = internalKey({ iat: now - 1_000, exp: now - 1 });
  const expired = await request("preview-a.test", "/", { headers: { "x-appwrite-key": expiredKey } });
  assert.equal(expired.status, 301);
  const standardKey = await request("preview-a.test", "/", { headers: { "x-appwrite-key": "standard_synthetic" } });
  assert.equal(standardKey.status, 301);

  const buildingAnonymous = await request("preview-building.test", "/");
  assert.equal(buildingAnonymous.status, 301);
  assert.match(header(buildingAnonymous, "cache-control"), /^no-store/);
  const buildingKey = internalKey({
    hostname: "preview-building.test",
    deploymentId: "static-building",
  });
  const buildingIgnored = await request("preview-building.test", "/", {
    headers: { "x-appwrite-key": buildingKey },
  });
  assert.equal(buildingIgnored.status, 200);
  assert.equal(buildingIgnored.body, "<h1>Building preview</h1>");
  const buildingStatusKey = internalKey({
    hostname: "preview-building.test",
    deploymentId: "static-building",
    deploymentStatusIgnored: false,
  });
  const buildingStatus = await request("preview-building.test", "/", {
    headers: { "x-appwrite-key": buildingStatusKey },
  });
  assert.equal(buildingStatus.status, 400);
  assert.match(buildingStatus.body, /Deployment is still building/);
  assert.match(buildingStatus.body, /build_not_ready/);
  passed("preview_internal_key_exemptions");

  process.stdout.write(
    JSON.stringify({ suite: "static-sites-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}