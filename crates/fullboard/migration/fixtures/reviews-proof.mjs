// Usage: node crates/fullboard/migration/fixtures/reviews-proof.mjs <worker bundle directory> <local D1 persistence directory>
//
// Applies nothing: run the D1 migrations into the persistence directory first (see
// reviews-proof.md), then this proof seeds two projects and imported reviews/reports and drives
// the real Worker over Miniflare:
//
//   crates/fullboard/worker/src/reviews.rs
//   crates/fullboard/worker/src/reviews/{query,repository,review,learning,report}.rs
//   crates/fullboard/worker/migrations/0109_reviews.sql
//
// It covers repository CRUD, the review lifecycle (queued -> processing -> completed), findings
// and learnings, query pagination, project isolation, the scope checks, and the deployment's
// explicit analysis limitation: no route queues an analysis, so an imported queued review stays
// queued, and repository tokens answer 501.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node reviews-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

// `setOptions` disposes the previous core. A background task it started (mail
// maintenance, dispatch) can still reject during or after the swap with
// ERR_DISPOSED. That is a Miniflare lifecycle artifact, not a review assertion,
// so it is ignored for this proof; every other error still fails the process.
const ignoreDisposed = (error) => {
  if (error?.code === "ERR_DISPOSED") return;
  console.error(error);
  process.exit(1);
};
process.on("unhandledRejection", ignoreDisposed);
process.on("uncaughtException", ignoreDisposed);

const here = dirname(fileURLToPath(import.meta.url));
const reviewSecret = "synthetic-reviews-secret";
const projectA = "reviews-a";
const projectB = "reviews-b";
const keyA = "standard_reviews_a_key";
const keyB = "standard_reviews_b_key";
const readOnlyKey = "standard_reviews_read_key";
const scopesA = ["reviews.read", "reviews.write", "reports.read", "reports.write", "insights.read"];
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "reviews-proof:" + scenario, status: "passed" });
const stamp = () => new Date().toISOString();

function options(secret) {
  const bindings = {
    APP_LOCALE: "en",
    APP_STORAGE_ANTIVIRUS: "disabled",
    APP_STORAGE_SIGNATURE: "local",
    _APP_OPENSSL_KEY_V1: "synthetic-reviews-key",
  };
  if (secret) {
    bindings._APP_REVIEWS_SECRET = secret;
  }
  return convertV4MiniflareOptions({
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
    queueProducers: { EVENTS: "reviews-proof-events" },
    // No consumer: this proof asserts review state, not queue delivery, and an
    // in-flight batch on the consumer races with the binding swap below.

    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings,
  });
}

async function request(method, path, { project, key, secret, json, query, status = 200, raw = false } = {}) {
  const headers = {};
  if (project) headers["x-appwrite-project"] = project;
  if (key) headers["x-appwrite-key"] = key;
  if (secret) headers["x-appwrite-reviews-secret"] = secret;
  if (json !== undefined) headers["content-type"] = "application/json";
  let target = "http://127.0.0.1/v1" + path;
  if (query) {
    const parts = [];
    for (const [name, value] of Object.entries(query)) {
      if (name === "queries") {
        value.forEach((entry, index) => parts.push(`queries[${index}]=${encodeURIComponent(entry)}`));
      } else {
        parts.push(`${encodeURIComponent(name)}=${encodeURIComponent(value)}`);
      }
    }
    if (parts.length) target += "?" + parts.join("&");
  }
  const response = await runtime.dispatchFetch(target, {
    method,
    headers,
    body: json === undefined ? undefined : JSON.stringify(json),
  });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  if (status === 204) {
    assert.equal(text, "", `${method} ${path} returns no content`);
    return { status: response.status, body: null };
  }
  const body = JSON.parse(text);
  return raw ? { status: response.status, body, text } : { status: response.status, body };
}

const admin = { project: projectA, key: keyA };
const other = { project: projectB, key: keyB };
const service = (payload = {}) => ({ secret: reviewSecret, json: { projectId: projectA, ...payload } });

let runtime;
let db;

async function seed() {
  const digest = (value) => createHash("sha256").update(value).digest("hex");
  await db.batch([
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(projectA),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(projectB),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(projectA, digest(keyA), JSON.stringify(scopesA)),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(projectB, digest(keyB), JSON.stringify(scopesA)),
    db
      .prepare("INSERT INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(projectA, digest(readOnlyKey), JSON.stringify(["reviews.read"])),
  ]);
  const at = stamp();
  const installation = db.prepare(
    "INSERT INTO platform_review_installations(project_id,id,provider,provider_installation_id,organization,created_at,updated_at) VALUES(?,?,?,?,?,?,?)",
  );
  await db.batch([
    installation.bind(projectA, "inst-a", "github", "42954928", "reviews-a", at, at),
    installation.bind(projectB, "inst-b", "github", "42954929", "reviews-b", at, at),
    installation.bind(projectA, "inst-gitlab", "gitlab", "77", "reviews-a", at, at),
    db
      .prepare(
        "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization,created_at,updated_at) VALUES(?,?,?,?,?,?,?)",
      )
      .bind(projectA, "inst-vcs", "github", "42954930", "reviews-a", at, at),
  ]);
}

async function repositorySequence(repositoryId) {
  const row = await db
    .prepare("SELECT sequence FROM platform_review_repositories WHERE project_id=?1 AND id=?2")
    .bind(projectA, repositoryId)
    .first();
  assert.ok(row, "repository row exists");
  return row.sequence;
}

async function importReview(repository, { id, pull, author = "", status = "queued", sequence, trigger = "opened" }) {
  await db
    .prepare(
      "INSERT INTO platform_review_reviews(project_id,id,sequence,repository_id,repository_sequence," +
        "provider_repository_id,provider_pull_request_id,provider_pull_request_author,trigger,status," +
        "strength,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'normal',?11,?11)",
    )
    .bind(projectA, id, sequence ?? null, repository.id, repository.sequence, "943139433", String(pull), author, trigger, status, stamp())
    .run();
  return id;
}

async function complete(reviewId, verdict, tier, findings = []) {
  await request("PATCH", `/reviews/${reviewId}/status`, {
    ...service({
      status: "processing",
      headSha: "b".repeat(40),
      baseSha: "c".repeat(40),
    }),
    status: 204,
  });
  await request("PATCH", `/reviews/${reviewId}/status`, {
    ...service({
      status: "completed",
      verdict,
      tier,
      tierReason: "Settled by the proof.",
      summary: "Synthetic review.",
      walkthrough: [{ path: "src/index.ts", change: "Reads the user." }],
      providerReviewId: 1834620151,
      findings,
    }),
    status: 204,
  });
}

try {
  runtime = new Miniflare(options(reviewSecret));
  db = await runtime.getD1Database("PLATFORM");
  await seed();

  // --- Repository CRUD ------------------------------------------------------
  const created = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-a", providerRepositoryId: "943139433" },
    status: 201,
  });
  const repository = created.body;
  assert.match(repository.$id, /^reviews-/);
  assert.equal(repository.installationId, "inst-a");
  assert.equal(repository.providerRepositoryId, "943139433");
  assert.equal(repository.strength, "normal");
  assert.ok(repository.$createdAt);
  passed("repository_create");

  const listed = await request("GET", "/reviews/repositories", admin);
  assert.equal(listed.body.total, 1);
  assert.equal(listed.body.repositories[0].$id, repository.$id);
  passed("repository_list");

  const strengthened = await request("PATCH", `/reviews/repositories/${repository.$id}/strength`, {
    ...admin,
    json: { strength: "expert" },
  });
  assert.equal(strengthened.body.strength, "expert");
  assert.equal(strengthened.body.$id, repository.$id);
  passed("repository_strength");

  const duplicate = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-a", providerRepositoryId: "943139433" },
    status: 409,
  });
  assert.equal(duplicate.body.type, "review_repository_already_exists");
  const invalidStrength = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-a", providerRepositoryId: "943139434", strength: "max" },
    status: 400,
  });
  assert.equal(invalidStrength.body.type, "general_argument_invalid");
  const nonNumeric = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-a", providerRepositoryId: "not-a-number" },
    status: 400,
  });
  assert.equal(nonNumeric.body.type, "general_argument_invalid");
  const missingInstallation = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "missing", providerRepositoryId: "943139435" },
    status: 404,
  });
  assert.equal(missingInstallation.body.type, "installation_not_found");
  const otherInstallation = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-b", providerRepositoryId: "943139435" },
    status: 404,
  });
  assert.equal(otherInstallation.body.type, "installation_not_found");
  const nonGithub = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-gitlab", providerRepositoryId: "943139435" },
    status: 400,
  });
  assert.equal(nonGithub.body.type, "general_argument_invalid");
  const readOnly = await request("POST", "/reviews/repositories", {
    project: projectA,
    key: readOnlyKey,
    json: { installationId: "inst-a", providerRepositoryId: "943139435" },
    status: 401,
  });
  assert.equal(readOnly.body.type, "general_unauthorized_scope");
  passed("repository_validation_and_scopes");

  const installation = await request("PATCH", "/reviews/installations/inst-a", {
    ...admin,
    json: { newRepositories: true },
  });
  assert.equal(installation.body.$id, "inst-a");
  assert.equal(installation.body.reviewNewRepositories, true);
  const foreignInstallation = await request("PATCH", "/reviews/installations/inst-b", {
    ...admin,
    json: { newRepositories: true },
    status: 404,
  });
  assert.equal(foreignInstallation.body.type, "installation_not_found");
  const invalidBool = await request("PATCH", "/reviews/installations/inst-a", {
    ...admin,
    json: { newRepositories: "maybe" },
    status: 400,
  });
  assert.equal(invalidBool.body.type, "general_argument_invalid");
  passed("installation_update");

  // A VCS installation is resolved, mirrored into the reviews table, and its flag is written to
  // both tables so either consumer sees the same setting.
  const vcsRepository = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-vcs", providerRepositoryId: "943139436" },
    status: 201,
  });
  assert.equal(vcsRepository.body.installationId, "inst-vcs");
  const mirrored = await db
    .prepare("SELECT provider FROM platform_review_installations WHERE project_id=?1 AND id='inst-vcs'")
    .bind(projectA)
    .first();
  assert.ok(mirrored, "a VCS-only installation is mirrored for the repository foreign key");
  assert.equal(mirrored.provider, "github");
  const vcsUpdate = await request("PATCH", "/reviews/installations/inst-vcs", {
    ...admin,
    json: { newRepositories: true },
  });
  assert.equal(vcsUpdate.body.reviewNewRepositories, true);
  const vcsRow = await db
    .prepare("SELECT review_new_repositories FROM platform_vcs_installations WHERE project_id=?1 AND id='inst-vcs'")
    .bind(projectA)
    .first();
  assert.equal(vcsRow.review_new_repositories, 1);
  await request("DELETE", `/reviews/repositories/${vcsRepository.body.$id}`, { ...admin, status: 204 });
  passed("installation_shared_with_vcs");

  const repositorySequenceValue = await repositorySequence(repository.$id);
  const repo = { id: repository.$id, sequence: repositorySequenceValue };

  // --- Review lifecycle -----------------------------------------------------
  await importReview(repo, { id: "rv-life-1", pull: 101, author: "alice" });
  const queued = await request("GET", "/reviews", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "providerPullRequestId", values: ["101"] })] },
  });
  assert.equal(queued.body.total, 1);
  assert.equal(queued.body.reviews[0].status, "queued");
  assert.deepEqual(queued.body.reviews[0].findings, []);
  assert.equal(queued.body.reviews[0].strength, "normal");
  passed("review_imported_queued");

  const missingReview = await request("GET", "/reviews/missing", { ...admin, status: 404 });
  assert.equal(missingReview.body.type, "review_not_found");

  await request("PATCH", "/reviews/rv-life-1/status", {
    ...service({ status: "processing", headSha: "a".repeat(40), baseSha: "c".repeat(40) }),
    status: 204,
  });
  const processing = await request("GET", "/reviews/rv-life-1", admin);
  assert.equal(processing.body.status, "processing");
  assert.equal(processing.body.providerCommitHash, "a".repeat(40));
  assert.ok(processing.body.startedAt);
  passed("review_processing");

  await request("POST", "/reviews/rv-life-1/events", {
    ...service({
      events: [
        { type: "tool_call", at: "2026-10-27T15:00:00.000Z", data: { tool: "read_file" } },
        { type: "tool.list_files", at: "2026-10-27T15:00:01.000Z", data: {} },
      ],
    }),
    status: 204,
  });
  const events = await request("GET", "/reviews/rv-life-1/events", admin);
  assert.equal(events.body.total, 2);
  assert.deepEqual(events.body.events.map((event) => event.type), ["tool_call", "tool.list_files"]);
  assert.deepEqual(events.body.events[0].data, { tool: "read_file" });
  passed("review_events");

  const badEvent = await request("POST", "/reviews/rv-life-1/events", {
    ...service({ events: [{ type: "tool_call", at: "not a date", data: {} }] }),
    status: 400,
  });
  assert.equal(badEvent.body.type, "general_argument_invalid");

  await request("POST", "/reviews/rv-life-1/usage", {
    ...service({
      usage: [
        {
          role: "review",
          provider: "anthropic",
          model: "claude",
          inputTokens: 1200,
          outputTokens: 300,
          durationMs: 4100,
        },
      ],
    }),
    status: 204,
  });
  const usageRows = await db
    .prepare("SELECT count(*) AS total FROM platform_review_usage WHERE project_id=?1 AND resource_id=?2")
    .bind(projectA, "rv-life-1")
    .first();
  assert.equal(usageRows.total, 1);
  const badUsage = await request("POST", "/reviews/rv-life-1/usage", {
    ...service({ usage: [{ role: "review", provider: "anthropic", model: "claude", inputTokens: -1 }] }),
    status: 400,
  });
  assert.equal(badUsage.body.type, "general_argument_invalid");
  passed("review_usage");

  await request("PATCH", "/reviews/rv-life-1/status", {
    ...service({
      status: "completed",
      verdict: "request_changes",
      tier: "C",
      tierReason: "Two findings are open.",
      summary: "Two findings.",
      walkthrough: [{ path: "src/index.ts", change: "Reads the user." }],
      providerReviewId: 1834620151,
      findings: [
        {
          path: "src/index.ts",
          startLine: 12,
          endLine: 14,
          severity: "critical",
          category: "security",
          title: "Unvalidated input",
          body: "`user` is not checked.",
          suggestion: "if (!user) return;",
          status: "posted",
          providerCommentId: 2468013579,
        },
        {
          path: "src/index.ts",
          startLine: 20,
          endLine: 20,
          severity: "major",
          category: "bug",
          title: "Missing null check",
          body: "`user` can be null here.",
          status: "posted",
        },
        {
          path: "src/index.ts",
          startLine: 30,
          endLine: 30,
          severity: "minor",
          category: "style",
          title: "Unused import",
          body: "`fs` is not used.",
          status: "dropped",
          dropReason: "Not confirmed by verification.",
        },
      ],
    }),
    status: 204,
  });
  const completed = await request("GET", "/reviews/rv-life-1", admin);
  assert.equal(completed.body.status, "completed");
  assert.equal(completed.body.verdict, "request_changes");
  assert.equal(completed.body.tier, "C");
  assert.equal(completed.body.providerReviewId, "1834620151");
  assert.deepEqual(completed.body.walkthrough, [{ path: "src/index.ts", change: "Reads the user." }]);
  assert.equal(completed.body.findings.length, 3);
  assert.equal(completed.body.findings[0].severity, "critical");
  assert.equal(completed.body.findings[0].providerCommentId, "2468013579");
  assert.equal(completed.body.findings[2].status, "dropped");
  passed("review_completed_with_findings");

  const again = await request("PATCH", "/reviews/rv-life-1/status", {
    ...service({ status: "processing", headSha: "a".repeat(40), baseSha: "c".repeat(40) }),
    status: 409,
  });
  assert.equal(again.body.type, "review_status_invalid");
  const invalidFinding = await request("PATCH", "/reviews/rv-other/status", { ...service(), status: 404 });
  assert.equal(invalidFinding.body.type, "review_not_found");

  await importReview(repo, { id: "rv-bad", pull: 102 });
  const badFinding = await request("PATCH", "/reviews/rv-bad/status", {
    ...service({
      status: "completed",
      verdict: "comment",
      tier: "B",
      findings: [
        {
          path: "src/index.ts",
          startLine: 1,
          endLine: 1,
          severity: "bogus",
          category: "bug",
          title: "Bad severity",
          body: "Nope.",
        },
      ],
    }),
    status: 400,
  });
  assert.equal(badFinding.body.type, "general_argument_invalid");
  const stillQueued = await request("GET", "/reviews/rv-bad", admin);
  assert.equal(stillQueued.body.status, "queued", "an invalid report leaves the review untouched");
  passed("review_status_validation");

  const badProcessing = await request("PATCH", "/reviews/rv-bad/status", {
    ...service({ status: "processing" }),
    status: 400,
  });
  assert.equal(badProcessing.body.type, "general_argument_invalid");

  // --- Findings and learnings ----------------------------------------------
  const pullReviews = await request("GET", `/reviews/repositories/${repo.id}/pulls/101/reviews`, {
    secret: reviewSecret,
    query: { projectId: projectA },
  });
  assert.equal(pullReviews.body.reviews.length, 1);
  assert.equal(pullReviews.body.reviews[0].id, "rv-life-1");
  assert.equal(pullReviews.body.reviews[0].status, "completed");
  assert.equal(pullReviews.body.reviews[0].headSha, "a".repeat(40));
  assert.equal(pullReviews.body.reviews[0].summary, "Two findings.");

  const pullFindings = await request("GET", `/reviews/repositories/${repo.id}/pulls/101/findings`, {
    secret: reviewSecret,
    query: { projectId: projectA },
  });
  assert.equal(pullFindings.body.findings.length, 3);
  const critical = pullFindings.body.findings[0];
  const major = pullFindings.body.findings[1];
  const dropped = pullFindings.body.findings[2];
  assert.equal(critical.providerCommentId, 2468013579);
  assert.equal(dropped.providerCommentId, null);
  assert.equal(dropped.dropReason, "Not confirmed by verification.");

  await request("PATCH", `/reviews/repositories/${repo.id}/pulls/101/findings/status`, {
    secret: reviewSecret,
    json: {
      projectId: projectA,
      findingIds: [critical.id, dropped.id],
      status: "resolved",
      reason: "Fixed in the latest commit.",
      from: "posted",
    },
    status: 204,
  });
  const settled = await request("GET", `/reviews/repositories/${repo.id}/pulls/101/findings`, {
    secret: reviewSecret,
    query: { projectId: projectA },
  });
  const byTitle = Object.fromEntries(settled.body.findings.map((finding) => [finding.title, finding]));
  assert.equal(byTitle["Unvalidated input"].status, "resolved");
  assert.equal(byTitle["Unused import"].status, "dropped", "a dropped finding is not moved by from=posted");

  const badFindingStatus = await request("PATCH", `/reviews/repositories/${repo.id}/pulls/101/findings/status`, {
    secret: reviewSecret,
    json: { projectId: projectA, findingIds: [major.id], status: "open" },
    status: 400,
  });
  assert.equal(badFindingStatus.body.type, "general_argument_invalid");

  await request("PATCH", `/reviews/repositories/${repo.id}/pulls/101/findings/status`, {
    secret: reviewSecret,
    json: { projectId: projectA, findingIds: [major.id], status: "dismissed", reason: "Settled.", from: "posted" },
    status: 204,
  });
  passed("findings_status");

  await request("PATCH", "/reviews/rv-life-1/tier", {
    ...service({ tier: "S", tierReason: "Nothing is open." }),
    status: 204,
  });
  const regraded = await request("GET", "/reviews/rv-life-1", admin);
  assert.equal(regraded.body.tier, "S");
  const badTier = await request("PATCH", "/reviews/rv-bad/tier", {
    ...service({ tier: "S" }),
    status: 409,
  });
  assert.equal(badTier.body.type, "review_status_invalid");
  passed("review_tier");

  await request("POST", `/reviews/repositories/${repo.id}/learnings`, {
    ...service({
      body: "Do not flag image sizes in assets/.",
      author: "appwrite-test",
      sourceUrl: "https://github.com/appwrite-test/svelte-starter/pull/101#issuecomment-1",
    }),
    status: 204,
  });
  await request("POST", `/reviews/repositories/${repo.id}/learnings`, {
    ...service({
      body: "Prefer early returns.",
      author: "appwrite-test",
      sourceUrl: `https://github.com/appwrite-test/svelte-starter/pull/101#${"x".repeat(3000)}`,
    }),
    status: 204,
  });
  const serviceLearnings = await request("GET", `/reviews/repositories/${repo.id}/learnings`, {
    secret: reviewSecret,
    query: { projectId: projectA },
  });
  assert.deepEqual(serviceLearnings.body.learnings, [
    "Do not flag image sizes in assets/.",
    "Prefer early returns.",
  ]);
  const learnings = await request("GET", "/reviews/learnings", admin);
  assert.equal(learnings.body.total, 2);
  assert.equal(learnings.body.learnings[0].sourceUrl, "https://github.com/appwrite-test/svelte-starter/pull/101#issuecomment-1");
  assert.equal(learnings.body.learnings[1].sourceUrl, "", "a link longer than the column is dropped");
  const invalidLearning = await request("POST", `/reviews/repositories/${repo.id}/learnings`, {
    ...service({ body: "Remember.", author: "appwrite-test", sourceUrl: "not a url" }),
    status: 400,
  });
  assert.equal(invalidLearning.body.type, "general_argument_invalid");
  const deleted = await request("DELETE", `/reviews/learnings/${learnings.body.learnings[0].$id}`, { ...admin, status: 204 });
  assert.equal(deleted.body, null);
  const deletedAgain = await request("DELETE", `/reviews/learnings/${learnings.body.learnings[0].$id}`, {
    ...admin,
    status: 404,
  });
  assert.equal(deletedAgain.body.type, "review_learning_not_found");
  passed("learnings");

  // --- Pagination -----------------------------------------------------------
  for (const [index, pull] of [301, 302, 303].entries()) {
    await importReview(repo, { id: `rv-page-${index + 1}`, pull });
  }
  const pageOne = await request("GET", "/reviews", {
    ...admin,
    query: {
      queries: [
        JSON.stringify({ method: "startsWith", attribute: "providerPullRequestId", values: ["30"] }),
        JSON.stringify({ method: "orderAsc", attribute: "$sequence" }),
        JSON.stringify({ method: "limit", values: [2] }),
      ],
    },
  });
  assert.equal(pageOne.body.total, 3);
  assert.deepEqual(pageOne.body.reviews.map((review) => review.$id), ["rv-page-1", "rv-page-2"]);
  const cursor = await request("GET", "/reviews", {
    ...admin,
    query: {
      queries: [
        JSON.stringify({ method: "startsWith", attribute: "providerPullRequestId", values: ["30"] }),
        JSON.stringify({ method: "orderAsc", attribute: "$sequence" }),
        JSON.stringify({ method: "limit", values: [2] }),
        JSON.stringify({ method: "cursorAfter", values: ["rv-page-2"] }),
      ],
    },
  });
  assert.deepEqual(cursor.body.reviews.map((review) => review.$id), ["rv-page-3"]);
  const noTotal = await request("GET", "/reviews", {
    ...admin,
    query: { total: "false", queries: [JSON.stringify({ method: "limit", values: [1] })] },
  });
  assert.equal(noTotal.body.total, 0);
  assert.equal(noTotal.body.reviews.length, 1);
  const badLimit = await request("GET", "/reviews", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "limit", values: [0] })] },
    status: 400,
  });
  assert.equal(badLimit.body.type, "general_query_invalid");
  const badAttribute = await request("GET", "/reviews", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "body", values: ["x"] })] },
    status: 400,
  });
  assert.equal(badAttribute.body.type, "general_query_invalid");
  const missingCursor = await request("GET", "/reviews", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "cursorAfter", values: ["missing"] })] },
    // GENERAL_CURSOR_NOT_FOUND is a 400 in app/config/errors.php; the frozen
    // reference answers 400 (Reviews/Http/Reviews/XList.php:91).
    status: 400,
  });
  assert.equal(missingCursor.body.type, "general_cursor_not_found");
  passed("pagination");

  // --- Authors and categories ----------------------------------------------
  const second = await importReview(repo, { id: "rv-life-2", pull: 101, author: "alice" });
  await complete(second, "approve", "A");
  const bob = await importReview(repo, { id: "rv-life-3", pull: 103, author: "bob" });
  await complete(bob, "approve", "S");

  const authors = await request("GET", "/reviews/authors", {
    ...admin,
    query: { repositoryId: repo.id },
  });
  assert.equal(authors.body.total, 2);
  assert.deepEqual(authors.body.authors.map((author) => author.author), ["alice", "bob"]);
  const alice = authors.body.authors[0];
  assert.equal(alice.pulls, 1);
  assert.equal(alice.reviews, 2);
  assert.equal(alice.approved, 1);
  assert.equal(alice.approvedFirst, 0);
  assert.equal(alice.findings, 2, "dropped findings are not counted");
  assert.equal(alice.critical, 1);
  assert.equal(alice.major, 1);
  assert.equal(alice.resolved, 1);
  assert.equal(alice.dismissed, 1);
  assert.equal(alice.tier, "A");
  assert.ok(alice.lastReviewAt);
  assert.equal(authors.body.authors[1].tier, "S");

  const categories = await request("GET", "/reviews/categories", {
    ...admin,
    query: { repositoryId: repo.id },
  });
  assert.equal(categories.body.total, 2);
  assert.deepEqual(categories.body.categories.map((category) => category.category), ["bug", "security"]);
  assert.deepEqual(categories.body.categories[0], {
    category: "bug",
    findings: 1,
    resolved: 0,
    dismissed: 1,
  });
  assert.deepEqual(categories.body.categories[1], {
    category: "security",
    findings: 1,
    resolved: 1,
    dismissed: 0,
  });
  const invalidRange = await request("GET", "/reviews/authors", {
    ...admin,
    query: { repositoryId: repo.id, range: "1y" },
    status: 400,
  });
  assert.equal(invalidRange.body.type, "general_argument_invalid");
  passed("authors_and_categories");

  // --- Isolation and internal auth -----------------------------------------
  const foreignList = await request("GET", "/reviews", other);
  assert.equal(foreignList.body.total, 0);
  const foreignReview = await request("GET", "/reviews/rv-life-1", { ...other, status: 404 });
  assert.equal(foreignReview.body.type, "review_not_found");
  const foreignRepository = await request("GET", `/reviews/repositories/${repo.id}/pulls/101/reviews`, {
    secret: reviewSecret,
    query: { projectId: projectB },
    status: 404,
  });
  assert.equal(foreignRepository.body.type, "repository_not_found");
  const foreignRepositoryAdmin = await request("DELETE", `/reviews/repositories/${repo.id}`, { ...other, status: 404 });
  assert.equal(foreignRepositoryAdmin.body.type, "repository_not_found");
  const unauthorized = await request("PATCH", "/reviews/rv-life-1/status", {
    json: { projectId: projectA, status: "failed", reason: "Nope." },
    status: 401,
  });
  assert.equal(unauthorized.body.type, "user_unauthorized");
  const wrongSecret = await request("PATCH", "/reviews/rv-life-1/status", {
    secret: "wrong-secret",
    json: { projectId: projectA, status: "failed", reason: "Nope." },
    status: 401,
  });
  assert.equal(wrongSecret.body.type, "user_unauthorized");
  const missingProject = await request("GET", "/reviews", {
    project: "missing-project",
    key: keyA,
    status: 404,
  });
  assert.equal(missingProject.body.type, "project_not_found");
  const noProjectHeader = await request("GET", "/reviews", { key: keyA, status: 401 });
  assert.equal(noProjectHeader.body.type, "user_unauthorized");
  const anonymous = await request("GET", "/reviews", { project: projectA, status: 401 });
  assert.equal(anonymous.body.type, "user_unauthorized");
  passed("isolation_and_auth");

  // --- Manual analysis ----------------------------------------------------
  // `POST /v1/reviews` runs the schema analyzer synchronously (ported with the
  // reviews engine); a stored review can still be imported in the queued state.
  const createReview = await request("POST", "/reviews", {
    ...admin,
    json: { trigger: "manual" },
    status: 201,
  });
  assert.ok(createReview.body.$id, "the manual review is stored");
  assert.equal(createReview.body.status, "completed", "the manual analysis completes synchronously");
  await request("DELETE", `/reviews/${createReview.body.$id}`, { ...admin, status: 204 });
  const untouched = await request("GET", "/reviews/rv-bad", admin);
  assert.equal(untouched.body.status, "queued", "nothing in this deployment runs an analysis");
  assert.equal(untouched.body.summary, "");
  assert.deepEqual(untouched.body.findings, []);
  const importedCompleted = await request("GET", "/reviews/rv-life-1", admin);
  assert.equal(importedCompleted.body.status, "completed", "imported reviews stay readable");

  const tokenMissing = await request("POST", "/reviews/repositories/missing/tokens", {
    secret: reviewSecret,
    json: { projectId: projectA },
    status: 404,
  });
  assert.equal(tokenMissing.body.type, "repository_not_found");
  const token = await request("POST", `/reviews/repositories/${repo.id}/tokens`, {
    secret: reviewSecret,
    json: { projectId: projectA },
    status: 501,
  });
  assert.equal(token.body.type, "general_service_unsupported");

  const chat = await request("POST", `/reviews/repositories/${repo.id}/usage`, {
    secret: reviewSecret,
    json: {
      projectId: projectA,
      pullNumber: 101,
      commentId: 55,
      usage: [
        { role: "chat", provider: "anthropic", model: "claude", inputTokens: 1, outputTokens: 1, durationMs: 1 },
      ],
    },
    status: 404,
  });
  assert.equal(chat.body.type, "review_chat_not_found");
  const noPull = await request("POST", `/reviews/repositories/${repo.id}/usage`, {
    secret: reviewSecret,
    json: { projectId: projectA, commentId: 55, usage: [] },
    status: 400,
  });
  assert.equal(noPull.body.type, "general_argument_invalid");
  passed("analysis_limitation");

  // --- Reports and insights (imported only) --------------------------------
  const at = stamp();
  await db
    .prepare(
      "INSERT INTO platform_reports(project_id,id,type,title,summary,target_type,target,categories,analyzed_at,created_at,updated_at)" +
        " VALUES(?1,'report-a','lighthouse','Lighthouse audit','Score 78.','urls','https://appwrite.io/',?2,?3,?3,?3)",
    )
    .bind(projectA, JSON.stringify(["performance", "accessibility"]), at)
    .run();
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_insights(project_id,id,report_id,report_sequence,type,severity,status,resource_type,resource_id,title,summary,ctas,analyzed_at,created_at,updated_at)" +
          " VALUES(?1,'insight-a1','report-a',(SELECT sequence FROM platform_reports WHERE project_id=?1 AND id='report-a')," +
          "'sitePerformance','warning','active','sites','home','Slow home page','Largest paint is late.',?2,?3,?3,?3)",
      )
      .bind(projectA, JSON.stringify([{ label: "Open site", service: "sites", method: "get", params: { siteId: "home" } }]), at),
    db
      .prepare(
        "INSERT INTO platform_insights(project_id,id,report_id,report_sequence,type,severity,status,resource_type,resource_id,title,summary,analyzed_at,created_at,updated_at)" +
          " VALUES(?1,'insight-a2','report-a',(SELECT sequence FROM platform_reports WHERE project_id=?1 AND id='report-a')," +
          "'siteSeo','critical','active','sites','home','Missing description','No meta description.',?2,?2,?2)",
      )
      .bind(projectA, at),
  ]);

  const reports = await request("GET", "/reports", admin);
  assert.equal(reports.body.total, 1);
  assert.equal(reports.body.reports[0].$id, "report-a");
  assert.equal(reports.body.reports[0].insights.length, 2);
  assert.deepEqual(reports.body.reports[0].categories, ["performance", "accessibility"]);
  const report = await request("GET", "/reports/report-a", admin);
  assert.equal(report.body.insights.length, 2);
  assert.equal(report.body.insights[0].ctas[0].label, "Open site");
  const filteredReports = await request("GET", "/reports", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "type", values: ["audit"] })] },
  });
  assert.equal(filteredReports.body.total, 0);
  const foreignReport = await request("GET", "/reports/report-a", { ...other, status: 404 });
  assert.equal(foreignReport.body.type, "report_not_found");
  const missingReport = await request("GET", "/reports/missing", { ...admin, status: 404 });
  assert.equal(missingReport.body.type, "report_not_found");
  const insights = await request("GET", "/reports/report-a/insights", {
    ...admin,
    query: { queries: [JSON.stringify({ method: "equal", attribute: "severity", values: ["critical"] })] },
  });
  assert.equal(insights.body.total, 1);
  assert.equal(insights.body.insights[0].$id, "insight-a2");
  const insight = await request("GET", "/reports/report-a/insights/insight-a1", admin);
  assert.equal(insight.body.reportId, "report-a");
  const missingInsight = await request("GET", "/reports/report-a/insights/missing", { ...admin, status: 404 });
  assert.equal(missingInsight.body.type, "insight_not_found");
  const missingInsightReport = await request("GET", "/reports/missing/insights/missing", { ...admin, status: 404 });
  assert.equal(missingInsightReport.body.type, "report_not_found");
  const createReport = await request("POST", "/reports", {
    ...admin,
    json: { type: "audit", title: "Read-only check", targetType: "sites", target: "home" },
    status: 501,
  });
  assert.equal(createReport.body.type, "general_service_unsupported", "audit reports stay unsupported");
  const readOnlyDelete = await request("DELETE", "/reports/report-a", { project: projectA, key: readOnlyKey, status: 401 });
  assert.equal(readOnlyDelete.body.type, "general_unauthorized_scope");
  passed("reports_and_insights");

  const removed = await request("DELETE", "/reports/report-a", { ...admin, status: 204 });
  assert.equal(removed.body, null);
  const insightsLeft = await db
    .prepare("SELECT count(*) AS total FROM platform_insights WHERE project_id=?1")
    .bind(projectA)
    .first();
  assert.equal(insightsLeft.total, 0, "deleting a report removes its insights");
  const deletedReport = await request("GET", "/reports/report-a", { ...admin, status: 404 });
  assert.equal(deletedReport.body.type, "report_not_found");
  passed("report_delete_cascades");

  const repositoryDeleted = await request("DELETE", `/reviews/repositories/${repo.id}`, { ...admin, status: 204 });
  assert.equal(repositoryDeleted.body, null);
  const reviewsKept = await db
    .prepare("SELECT count(*) AS total FROM platform_review_reviews WHERE project_id=?1 AND repository_id=?2")
    .bind(projectA, repo.id)
    .first();
  assert.ok(reviewsKept.total >= 5, "turning code review off keeps the reviews it queued");
  const afterDelete = await request("GET", "/reviews/repositories", admin);
  assert.equal(afterDelete.body.total, 0);
  passed("repository_delete_keeps_reviews");

  // --- Reviews disabled without the secret --------------------------------
  // Replace the bindings in place: a second Miniflare on the same state
  // disposes the first while its queue consumer may still be dispatching.
  // Give an in-flight batch time to finish, then wait for the swapped instance
  // to be ready before the first request; otherwise Miniflare's response parser
  // rejects asynchronously with ERR_DISPOSED and masks the assertions below.
  await new Promise((done) => setTimeout(done, 2_000));
  await runtime.setOptions(options(null));
  await runtime.ready;
  // `setOptions` poisons the previous core's stubs, including the D1 handle
  // obtained before the swap: re-acquire it for the disabled-service section.
  db = await runtime.getD1Database("PLATFORM");

  const disabled = await request("POST", "/reviews/repositories", {
    ...admin,
    json: { installationId: "inst-a", providerRepositoryId: "943139433" },
    status: 403,
  });
  assert.equal(disabled.body.type, "general_service_disabled");
  const disabledInstallation = await request("PATCH", "/reviews/installations/inst-a", {
    ...admin,
    json: { newRepositories: true },
    status: 403,
  });
  assert.equal(disabledInstallation.body.type, "general_service_disabled");
  const disabledService = await request("PATCH", "/reviews/rv-bad/status", {
    secret: reviewSecret,
    json: { projectId: projectA, status: "failed", reason: "Nope." },
    status: 401,
  });
  assert.equal(disabledService.body.type, "user_unauthorized");
  const consoleStillReads = await request("GET", "/reviews", admin);
  assert.ok(consoleStillReads.body.total >= 5);
  passed("reviews_disabled_without_secret");

  process.stdout.write(
    JSON.stringify({
      suite: "reviews-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
} finally {
  await runtime?.dispose();
}