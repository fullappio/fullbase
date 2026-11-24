// Static site serving proof.
//
// Exercises the Worker's custom-domain and preview-URL serving against a real
// Miniflare D1 + R2 state: index and clean-URL resolution, directory redirects,
// SPA fallback, the documented custom-404 fallback, HEAD, byte ranges,
// conditional requests, percent-encoding, case sensitivity, `.env` withholding,
// path-traversal refusal, a missing deployment, a disabled site and
// cross-project isolation with identical project-visible identifiers.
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
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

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
// One digest for every asset set: project, site and deployment IDs plus the
// digest are all identical in A and B, so only the project-scoped R2 prefix can
// keep the two tenants apart.
const digest = "0123456789abcdef".repeat(4);
const modifiedAt = 1_767_225_600; // Thu, 01 Jan 2026 00:00:00 GMT
const lastModified = "Thu, 01 Jan 2026 00:00:00 GMT";
const cacheControl = "public, max-age=0, must-revalidate";
const cdnCacheControl = "no-store";
const html = "text/html; charset=utf-8";
const text = "text/plain; charset=utf-8";
const binary = "application/octet-stream";

const block = Buffer.from("0123456789abcdefghijklmnopqrstuv");
const secret = "A secret that must never be served";

async function cleanup() {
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
    await db.prepare("INSERT INTO platform_projects(id) VALUES(?1)").bind(project).run();
  }
}

async function seedSite({
  project,
  site,
  siteSequence,
  deployment,
  fallback = "",
  enabled = 1,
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
    .bind(project, deployment, "site", site, siteSequence, "972", 0, "ready", "static", fallback)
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

async function seedRule({ project, id, domain, deployment, site, trigger = "manual" }) {
  const document = JSON.stringify({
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
    .bind(project, id, domain, 1, "{}", document)
    .run();
}

async function request(host, path, init = {}) {
  const response = await runtime.dispatchFetch(`http://${host}${path}`, { redirect: "manual", ...init });
  const bytes = Buffer.from(await response.arrayBuffer());
  return { status: response.status, headers: response.headers, body: bytes.toString("utf8"), bytes };
}

function header(response, name) {
  return response.headers.get(name);
}

try {
  await cleanup();

  // Project A: a static site with a custom 404 fallback, a clean URL, a
  // directory index, a binary asset, a percent-encoded name and a synthetic
  // environment file.
  await seedSite({
    project: projectA,
    site: "static-shared",
    siteSequence: "861",
    deployment: "static-ready",
    fallback: "404.html",
    files: [
      { path: "index.html", body: "<h1>A index</h1>", type: html },
      { path: "guide.html", body: "<h1>Guide</h1>", type: html },
      { path: "docs/index.html", body: "<h1>Docs</h1>", type: html },
      { path: "assets/block.bin", body: block, type: binary },
      { path: "assets/Bonjour monde.txt", body: "bonjour", type: text },
      { path: "assets/secret-a.txt", body: secret, type: text },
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
      { path: "index.html", body: "<h1>SPA index</h1>", type: html },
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
  assert.ok(header(root, "x-appwrite-log-id"));
  const logged = await db
    .prepare("SELECT count(*) AS total FROM platform_site_logs WHERE project_id=?1 AND site_id=?2")
    .bind(projectA, "static-shared")
    .first();
  assert.ok(logged.total > 0, "the static request is recorded in the site log");
  passed("index_and_headers");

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

  const spa = await request("spa-a.test", "/client/route");
  assert.equal(spa.status, 200);
  assert.equal(spa.body, "<h1>SPA index</h1>");
  const spaSlash = await request("spa-a.test", "/client/route/");
  assert.equal(spaSlash.status, 200);
  assert.equal(spaSlash.body, "<h1>SPA index</h1>");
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

  // Traversal and separators inside a segment are rejected by the resolver, not
  // handed to the object store. The corrupt fallback path from static-hostile is
  // also refused, so its `../escape.txt` row stays unreachable.
  for (const path of [
    "/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
    "/assets/%2e%2e%2f%2e%2e%2findex.html",
    "/..%5c..%5cetc%5cpasswd",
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

  // A rule whose deployment does not exist, a disabled resource and a host
  // without a rule each keep their reference status and never serve an asset.
  const missing = await request("missing-a.test", "/");
  assert.equal(missing.status, 404);
  assert.equal(JSON.parse(missing.body).type, "deployment_not_found");
  const disabled = await request("disabled-a.test", "/");
  assert.equal(disabled.status, 404);
  assert.equal(JSON.parse(disabled.body).type, "site_not_found");
  const unknown = await request("nobody.test", "/not-a-route");
  assert.equal(unknown.status, 404);
  assert.equal(JSON.parse(unknown.body).type, "general_route_not_found");
  passed("missing_deployment_disabled_site_and_unknown_host");

  // Preview URLs require a Console session and redirect anonymous requests to
  // the Console preview route without touching the private asset.
  const preview = await request("preview-a.test", "/assets/block.bin?keep=1");
  assert.equal(preview.status, 302);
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
  passed("preview_redirect");

  process.stdout.write(
    JSON.stringify({ suite: "static-sites-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}