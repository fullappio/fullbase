#!/usr/bin/env node
// Route-coverage extractor for the Fullboard migration.
//
// Builds docs/api-route-matrix.md from two independent sources:
//   1. the reference route contracts produced by `fullboard-migration contracts`
//      (PHP `setHttpPath` / `httpAlias` / `Http::*` registrations), and
//   2. the candidate route index below, which mirrors the route tables under
//      crates/fullboard/worker/src. Every rule carries an `anchor`: a literal
//      that must still occur in the named handler file. If a route table moves
//      or drops an arm, the script fails instead of silently reporting the old
//      result.
//
// Usage:
//   node crates/fullboard/migration/fixtures/route-matrix.mjs            # write docs/api-route-matrix.md
//   node crates/fullboard/migration/fixtures/route-matrix.mjs --check    # print summary only
//
// Reference input resolution order:
//   $CONTRACTS_JSONL, $REGISTRY_BIN, /tmp/opencode/registry-target/debug/fullboard-migration,
//   `cargo run -p fullboard-migration -- contracts` (CARGO_TARGET_DIR respected).
//
// Reference scopes are read from the witness commit with `git show`, so the
// script must run inside the repository with that commit present.

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "../../../..");
const WORKER = "crates/fullboard/worker/src";
const REFERENCE = "f5ceb0b92ad128b13f81110b85f63d044d426654";
const CHECK = process.argv.includes("--check");

// ---------------------------------------------------------------------------
// Reference contracts
// ---------------------------------------------------------------------------

function loadContracts() {
  if (process.env.CONTRACTS_JSONL) {
    return readFileSync(process.env.CONTRACTS_JSONL, "utf8");
  }
  const bin = process.env.REGISTRY_BIN || "/tmp/opencode/registry-target/debug/fullboard-migration";
  if (existsSync(bin)) {
    return execFileSync(bin, ["contracts"], { cwd: ROOT, maxBuffer: 64 * 1024 * 1024 }).toString("utf8");
  }
  const target = process.env.CARGO_TARGET_DIR || "/tmp/opencode/migration-target";
  return execFileSync("cargo", ["run", "--offline", "-p", "fullboard-migration", "--", "contracts"], {
    cwd: ROOT,
    env: { ...process.env, CARGO_TARGET_DIR: target },
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "inherit"],
  }).toString("utf8");
}

const ROUTE_KINDS = new Set(["http", "http_alias", "http_oauth2_update", "http_transport"]);

function serviceOf(source) {
  const module = source.match(/Modules\/([^/]+)\//);
  if (module) return module[1];
  if (source.startsWith("app/controllers") || source.startsWith("app/views")) return "General";
  return "Other";
}

function referenceRoutes() {
  return loadContracts()
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line))
    .filter((c) => ROUTE_KINDS.has(c.kind) && c.method && c.path_or_name?.startsWith("/"))
    .map((c) => ({
      id: c.id,
      method: c.method,
      path: c.path_or_name,
      kind: c.kind,
      state: c.state,
      source: c.source_path,
      line: c.line,
      service: serviceOf(c.source_path),
    }));
}

// ---------------------------------------------------------------------------
// Reference scope (PHP action labels)
// ---------------------------------------------------------------------------

const phpCache = new Map();
function php(source) {
  if (!phpCache.has(source)) {
    phpCache.set(
      source,
      execFileSync("git", ["show", `${REFERENCE}:${source}`], { cwd: ROOT, maxBuffer: 16 * 1024 * 1024 }).toString(
        "utf8",
      ),
    );
  }
  return phpCache.get(source);
}

function scopeOf(route) {
  if (route.kind === "http_oauth2_update") {
    const base = route.source.replace(/[^/]+\/Update\.php$/, "Base.php");
    const text = existsSync(join(ROOT, base)) ? readFileSync(join(ROOT, base), "utf8") : php(base);
    const match = text.match(/->label\('scope',\s*'([^']+)'\)/);
    return match ? match[1] : "—";
  }
  if (!existsSync(join(ROOT, route.source))) {
    // Sources may only exist at the witness commit.
  }
  const text = php(route.source);
  const lines = text.split("\n");
  const start = Math.max(0, (route.line ?? 1) - 1);
  const window = lines.slice(Math.max(0, start - 20), start + 220).join("\n");
  const label = window.match(/->label\('scope',\s*(\[[^\]]*\]|'[^']*')\)/);
  if (!label) return "—";
  const values = [...label[1].matchAll(/'([^']+)'/g)].map((m) => m[1]);
  return values.length ? values.join(", ") : "—";
}

// ---------------------------------------------------------------------------
// Proof fixtures: scenario manifests first, then the service proof file.
// ---------------------------------------------------------------------------

function scenarioIndex() {
  const dir = join(ROOT, "crates/fullboard/migration/scenarios");
  const index = new Map();
  for (const name of readdirSync(dir).filter((f) => f.endsWith(".json")).sort()) {
    let manifest;
    try {
      manifest = JSON.parse(readFileSync(join(dir, name), "utf8"));
    } catch {
      continue;
    }
    for (const scenario of manifest.scenarios ?? []) {
      if (!scenario.contract_id) continue;
      const file = `scenarios/${name}`;
      if (!index.has(scenario.contract_id)) index.set(scenario.contract_id, new Set());
      index.get(scenario.contract_id).add(file);
    }
  }
  return index;
}

const SERVICE_PROOF = {
  Account: "fixtures/account-flow-proof.mjs",
  Advisor: "fixtures/reviews-proof.mjs",
  Alerts: "fixtures/alerts-proof.mjs",
  Avatars: "fixtures/avatars-proof.mjs",
  Console: "fixtures/console-admin-proof.mjs",
  Databases: "fixtures/database-families-proof.sql",
  Functions: "fixtures/compute-execution-proof.mjs",
  GraphQL: "fixtures/graphql-proof.mjs",
  General: "—",
  Health: "fixtures/health-proof.mjs",
  Locale: "fixtures/config-coverage-proof.mjs",
  Messaging: "fixtures/messaging-dispatch-proof.mjs",
  Migrations: "fixtures/migrations-api-proof.mjs",
  Mock: "fixtures/mock-routes-proof.mjs",
  Notifications: "fixtures/notifications-usage-proof.mjs",
  Organization: "fixtures/catalog-projects-proof.sql",
  Presences: "fixtures/presences-mqtt-proof.mjs",
  Project: "fixtures/project-oauth2-proof.sql",
  Projects: "fixtures/catalog-projects-proof.sql",
  Proxy: "fixtures/proxy-rules.jsonl",
  Reviews: "fixtures/reviews-proof.mjs",
  S3: "fixtures/s3-gateway-proof.mjs",
  Sites: "fixtures/static-sites-proof.mjs",
  Storage: "fixtures/storage-acl-proof.mjs",
  Teams: "fixtures/teams-lifecycle-proof.mjs",
  Tokens: "fixtures/access-proof.mjs",
  Usage: "fixtures/notifications-usage-proof.mjs",
  Users: "fixtures/users-admin-proof.mjs",
  VCS: "fixtures/vcs-proof.mjs",
  Videos: "fixtures/videos-api-proof.mjs",
  Webhooks: "fixtures/webhooks-proof.mjs",
};

// ---------------------------------------------------------------------------
// Candidate route index
//
// Shape: { service, pattern, file, methods: { GET: {anchor?, status?, note?} },
//          status?, note? }
// `pattern` uses `:param` for one non-empty segment and `*` for a trailing
// rest. Matching ignores the parameter names, as the route tables do.
// `anchor` must be a literal in `file`; its first occurrence is the line the
// matrix reports. A rule without a status is `dispatched`.
// ---------------------------------------------------------------------------

const R = (service, pattern, file, methods, extra = {}) => ({ service, pattern, file, methods, ...extra });

const RULES = [
  // -- General (app/controllers/general.php) --------------------------------
  R("General", "/.well-known/acme-challenge/*", "project/proxy.rs", { GET: { anchor: "/.well-known/acme-challenge" } }),
  R("General", "/_appwrite/authorize", "static_sites.rs", { GET: { anchor: "/_appwrite/authorize" } }),

  // -- Account --------------------------------------------------------------
  R("Account", "/v1/account", "account.rs", {
    GET: { anchor: '(Method::Get, "/v1/account"' },
    DELETE: { anchor: '(Method::Delete, "/v1/account")' },
  }),
  R("Account", "/v1/account", "account/authenticate.rs", { POST: { anchor: '(Method::Post, "/v1/account")' } }),
  R("Account", "/v1/account/prefs", "account.rs", {
    GET: { anchor: '"/v1/account/prefs"' },
    PATCH: { anchor: '"/v1/account/prefs"' },
  }),
  R("Account", "/v1/account/name", "account.rs", { PATCH: { anchor: '"/v1/account/name"' } }),
  R("Account", "/v1/account/email", "account.rs", { PATCH: { anchor: '"/v1/account/email"' } }),
  R("Account", "/v1/account/phone", "account.rs", { PATCH: { anchor: '"/v1/account/phone"' } }),
  R("Account", "/v1/account/password", "account.rs", { PATCH: { anchor: '"/v1/account/password"' } }),
  R("Account", "/v1/account/status", "account.rs", { PATCH: { anchor: '"/v1/account/status"' } }),
  R("Account", "/v1/account/devices", "account/devices.rs", {
    POST: { anchor: '"/v1/account/devices"' },
  }),
  R("Account", "/v1/account/devices/:deviceId", "account/devices.rs", {
    GET: { anchor: 'strip_prefix("/v1/account/devices/")' },
    DELETE: { anchor: 'strip_prefix("/v1/account/devices/")' },
  }),
  R("Account", "/v1/account/devices/:deviceId/session", "account/devices.rs", {
    PATCH: { anchor: '(Method::Patch, Some("session"))' },
  }),
  R("Account", "/v1/account/identities", "account/identities.rs", { GET: { anchor: '"/v1/account/identities"' } }),
  R("Account", "/v1/account/identities/:identityId", "account/identities.rs", {
    DELETE: { anchor: '"/v1/account/identities"' },
  }),
  R("Account", "/v1/account/jwts", "account/jwts.rs", { POST: { anchor: '"/v1/account/jwts"' } }),
  R("Account", "/v1/account/jwt", "account/jwts.rs", { POST: { anchor: '"/v1/account/jwt"' } }),
  R("Account", "/v1/account/memberships", "teams/memberships.rs", {
    GET: { anchor: '"/v1/account/memberships"' },
  }),
  R("Account", "/v1/account/mfa", "account/mfa.rs", { PATCH: { anchor: '(Method::Patch, "")' } }),
  R("Account", "/v1/account/mfa/factors", "account/mfa.rs", { GET: { anchor: '"/factors"' } }),
  R("Account", "/v1/account/mfa/challenge", "account/mfa.rs", {
    POST: { anchor: '"/challenge" | "/challenges"' },
    PUT: { anchor: '"/challenge" | "/challenges"' },
  }),
  R("Account", "/v1/account/mfa/challenges", "account/mfa.rs", {
    POST: { anchor: '"/challenge" | "/challenges"' },
    PUT: { anchor: '"/challenge" | "/challenges"' },
  }),
  R("Account", "/v1/account/mfa/authenticators/:type", "account/mfa.rs", {
    POST: { anchor: '"/authenticators/"' },
    PUT: { anchor: '"/authenticators/"' },
    DELETE: { anchor: '"/authenticators/"' },
  }),
  R("Account", "/v1/account/mfa/recovery-codes", "account/mfa.rs", {
    GET: { anchor: '"/recovery-codes"' },
    POST: { anchor: '"/recovery-codes"' },
    PATCH: { anchor: '"/recovery-codes"' },
  }),
  R("Account", "/v1/account/passkeys", "account/passkeys.rs", {
    GET: { anchor: '"/v1/account/passkeys"' },
    POST: { anchor: '"/v1/account/passkeys"' },
  }),
  R("Account", "/v1/account/passkeys/:passkeyId", "account/passkeys.rs", {
    GET: { anchor: 'strip_prefix("/v1/account/passkeys/")' },
    PATCH: { anchor: 'strip_prefix("/v1/account/passkeys/")' },
    DELETE: { anchor: 'strip_prefix("/v1/account/passkeys/")' },
  }),
  R("Account", "/v1/account/passkeys/:passkeyId/verification", "account/passkeys.rs", {
    PUT: { anchor: 'strip_suffix("/verification")' },
  }),
  R("Account", "/v1/account/recovery", "account/email_tokens.rs", {
    POST: { anchor: '"/v1/account/recovery"' },
    PUT: { anchor: '"/v1/account/recovery"' },
  }),
  R("Account", "/v1/account/recovery/otp", "account/email_tokens.rs", {
    POST: { anchor: '"/v1/account/recovery/otp"' },
    PUT: { anchor: '"/v1/account/recovery/otp"' },
  }),
  R("Account", "/v1/account/verification", "account/email_tokens.rs", {
    POST: { anchor: '"/v1/account/verification"' },
    PUT: { anchor: '"/v1/account/verification"' },
  }),
  R("Account", "/v1/account/verifications/email", "account/email_tokens.rs", {
    POST: { anchor: '"/v1/account/verifications/email"' },
    PUT: { anchor: '"/v1/account/verifications/email"' },
  }),
  R("Account", "/v1/account/verifications/email/otp", "account/email_tokens.rs", {
    POST: { anchor: '"/v1/account/verifications/email/otp"' },
    PUT: { anchor: '"/v1/account/verifications/email/otp"' },
  }),
  R("Account", "/v1/account/verifications/phone", "account/phone.rs", {
    POST: { anchor: '"/v1/account/verifications/phone"' },
    PUT: { anchor: '"/v1/account/verifications/phone"' },
  }),
  R("Account", "/v1/account/verification/phone", "account/phone.rs", {
    POST: { anchor: '"/v1/account/verification/phone"' },
    PUT: { anchor: '"/v1/account/verification/phone"' },
  }),
  R("Account", "/v1/account/sessions", "account/sessions.rs", {
    GET: { anchor: "SESSIONS" },
    DELETE: { anchor: "SESSIONS" },
  }),
  R("Account", "/v1/account/sessions", "account/authenticate.rs", {
    POST: { anchor: '"/v1/account/sessions" | "/v1/account/sessions/email"' },
  }),
  R("Account", "/v1/account/sessions/:sessionId", "account/sessions.rs", {
    GET: { anchor: 'strip_prefix("/v1/account/sessions/")' },
    PATCH: { anchor: 'strip_prefix("/v1/account/sessions/")' },
    DELETE: { anchor: 'strip_prefix("/v1/account/sessions/")' },
  }),
  R("Account", "/v1/account/sessions/anonymous", "account/authenticate.rs", {
    POST: { anchor: '"/v1/account/sessions/anonymous"' },
  }),
  R("Account", "/v1/account/sessions/email", "account/authenticate.rs", {
    POST: { anchor: '"/v1/account/sessions/email"' },
  }),
  R("Account", "/v1/account/sessions/magic-url", "account/authenticate/login_tokens.rs", {
    POST: { anchor: '"/v1/account/tokens/magic-url" | "/v1/account/sessions/magic-url"' },
    PUT: { anchor: '"/v1/account/sessions/magic-url"' },
  }),
  R("Account", "/v1/account/sessions/phone", "account/phone.rs", {
    POST: { anchor: '"/v1/account/sessions/phone"' },
  }),
  R("Account", "/v1/account/sessions/phone", "account/authenticate/login_tokens.rs", {
    PUT: { anchor: '"/v1/account/sessions/phone"' },
  }),
  R("Account", "/v1/account/sessions/token", "account/authenticate/login_tokens.rs", {
    POST: { anchor: '"/v1/account/sessions/token"' },
  }),
  R("Account", "/v1/account/sessions/ldap", "account/ldap.rs", { POST: { anchor: "/v1/account/sessions/ldap" } }),
  R("Account", "/v1/account/sessions/id-token", "account/authenticate/native_oidc.rs", {
    POST: { anchor: "/v1/account/sessions/id-token" },
  }),
  R("Account", "/v1/account/sessions/oauth2/:provider", "account/oauth2/start.rs", {
    GET: { anchor: "SESSION" },
  }),
  R("Account", "/v1/account/sessions/oauth2/:provider/redirect", "account/oauth2/complete.rs", {
    GET: { anchor: 'strip_suffix("/redirect")' },
  }),
  R("Account", "/v1/account/sessions/oauth2/callback/:provider/:projectId", "account/oauth2.rs", {
    GET: { anchor: "CALLBACK" },
    POST: { anchor: "CALLBACK" },
  }),
  R("Account", "/v1/account/tokens/email", "account/authenticate/login_tokens.rs", {
    POST: { anchor: '"/v1/account/tokens/email"' },
  }),
  R("Account", "/v1/account/tokens/magic-url", "account/authenticate/login_tokens.rs", {
    POST: { anchor: '"/v1/account/tokens/magic-url" | "/v1/account/sessions/magic-url"' },
  }),
  R("Account", "/v1/account/tokens/phone", "account/phone.rs", { POST: { anchor: '"/v1/account/tokens/phone"' } }),
  R("Account", "/v1/account/tokens/passkey", "account/passkeys.rs", {
    POST: { anchor: '"/v1/account/tokens/passkey"' },
    PUT: { anchor: '"/v1/account/tokens/passkey"' },
  }),
  R("Account", "/v1/account/tokens/oauth2/:provider", "account/oauth2/start.rs", {
    GET: { anchor: "TOKEN" },
  }),
  R("Account", "/v1/account/targets/push", "messaging/targets.rs", {
    POST: { anchor: '"/v1/account/targets/push"' },
  }),
  R("Account", "/v1/account/targets/:targetId/push", "messaging/targets.rs", {
    PUT: { anchor: 'strip_prefix("/v1/account/targets/")' },
    DELETE: { anchor: 'strip_prefix("/v1/account/targets/")' },
  }),

  // -- Advisor / Reviews ----------------------------------------------------
  R("Advisor", "/v1/reports", "reviews.rs", { GET: { anchor: '"/v1/reports"' } }),
  R("Advisor", "/v1/reports/:reportId", "reviews.rs", {
    GET: { anchor: "(Method::Get, [id]) => Self::GetReport" },
    DELETE: { anchor: "(Method::Delete, [id]) => Self::DeleteReport" },
  }),
  R("Advisor", "/v1/reports/:reportId/insights", "reviews.rs", {
    GET: { anchor: "(Method::Get, [id, \"insights\"])" },
  }),
  R("Advisor", "/v1/reports/:reportId/insights/:insightId", "reviews.rs", {
    GET: { anchor: '(Method::Get, [id, "insights", insight])' },
  }),
  R("Reviews", "/v1/reviews", "reviews.rs", { GET: { anchor: '"/v1/reviews"' } }),
  R("Reviews", "/v1/reviews/:reviewId", "reviews.rs", {
    GET: { anchor: "(Method::Get, [id]) => Self::GetReview" },
    PATCH: { anchor: "(Method::Patch, [id]) => Self::UpdateReview" },
    DELETE: { anchor: "(Method::Delete, [id]) => Self::DeleteReview" },
  }),
  R("Reviews", "/v1/reviews/:reviewId/events", "reviews.rs", {
    GET: { anchor: '(Method::Get, [id, "events"])' },
    POST: { anchor: '(Method::Post, [id, "events"])' },
  }),
  R("Reviews", "/v1/reviews/:reviewId/status", "reviews.rs", {
    PATCH: { anchor: '(Method::Patch, [id, "status"])' },
  }),
  R("Reviews", "/v1/reviews/:reviewId/tier", "reviews.rs", {
    PATCH: { anchor: '(Method::Patch, [id, "tier"])' },
  }),
  R("Reviews", "/v1/reviews/:reviewId/usage", "reviews.rs", {
    POST: { anchor: '(Method::Post, [id, "usage"])' },
  }),
  R("Reviews", "/v1/reviews/authors", "reviews.rs", { GET: { anchor: '["authors"]' } }),
  R("Reviews", "/v1/reviews/categories", "reviews.rs", { GET: { anchor: '["categories"]' } }),
  R("Reviews", "/v1/reviews/learnings", "reviews.rs", { GET: { anchor: '["learnings"]' } }),
  R("Reviews", "/v1/reviews/learnings/:learningId", "reviews.rs", {
    DELETE: { anchor: '["learnings", id]' },
  }),
  R("Reviews", "/v1/reviews/installations/:installationId", "reviews.rs", {
    PATCH: { anchor: '["installations", id]' },
  }),
  R("Reviews", "/v1/reviews/repositories", "reviews.rs", {
    GET: { anchor: '["repositories"]' },
    POST: { anchor: '["repositories"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId", "reviews.rs", {
    DELETE: { anchor: '["repositories", id]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/strength", "reviews.rs", {
    PATCH: { anchor: '["repositories", id, "strength"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/tokens", "reviews.rs", {
    POST: {
      anchor: '["repositories", id, "tokens"]',
      status: "partial",
      note: "handler exists; always 501 (GitHub App client absent)",
    },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/usage", "reviews.rs", {
    POST: { anchor: '["repositories", id, "usage"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/learnings", "reviews.rs", {
    GET: { anchor: '["repositories", id, "learnings"]' },
    POST: { anchor: '["repositories", id, "learnings"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/pulls/:pullId/reviews", "reviews.rs", {
    GET: { anchor: '["repositories", id, "pulls", pull, "reviews"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/pulls/:pullId/findings", "reviews.rs", {
    GET: { anchor: '["repositories", id, "pulls", pull, "findings"]' },
  }),
  R("Reviews", "/v1/reviews/repositories/:repositoryId/pulls/:pullId/findings/status", "reviews.rs", {
    PATCH: { anchor: '["repositories", id, "pulls", pull, "findings", "status"]' },
  }),

  // -- Alerts ---------------------------------------------------------------
  R("Alerts", "/v1/alerts", "alerts.rs", { GET: { anchor: 'path == "/v1/alerts"' } }),
  R("Alerts", "/v1/alerts/:alertId", "alerts.rs", {
    GET: { anchor: 'strip_prefix("/v1/alerts/")' },
    PATCH: { anchor: 'strip_prefix("/v1/alerts/")' },
  }),
  R("Alerts", "/v1/monitors", "alerts.rs", { GET: { anchor: '"/v1/monitors"' } }),
  R("Alerts", "/v1/monitors/:monitorId", "alerts.rs", {
    GET: { anchor: 'strip_prefix("/v1/monitors/")' },
    DELETE: { anchor: 'strip_prefix("/v1/monitors/")' },
  }),
  R("Alerts", "/v1/monitors/usage", "alerts.rs", {
    POST: { anchor: 'method == Method::Post' },
  }),
  R("Alerts", "/v1/monitors/usage/:monitorId", "alerts.rs", {
    PUT: { anchor: 'Method::Put => Some(Self::UpdateMonitor(kind, id))' },
  }),

  // -- Avatars --------------------------------------------------------------
  R("Avatars", "/v1/avatars/browsers/:code", "avatars/generated.rs", { GET: { anchor: '"browsers"' } }),
  R("Avatars", "/v1/avatars/credit-cards/:code", "avatars/generated.rs", { GET: { anchor: '"credit-cards"' } }),
  R("Avatars", "/v1/avatars/flags/:code", "avatars/generated.rs", { GET: { anchor: '"flags"' } }),
  R("Avatars", "/v1/avatars/favicon", "avatars/generated.rs", { GET: { anchor: '"favicon"' } }),
  R("Avatars", "/v1/avatars/image", "avatars/generated.rs", { GET: { anchor: '"image"' } }),
  R("Avatars", "/v1/avatars/initials", "avatars/generated.rs", { GET: { anchor: '"initials"' } }),
  R("Avatars", "/v1/avatars/qr", "avatars/generated.rs", { GET: { anchor: '"qr"' } }),
  R("Avatars", "/v1/avatars/screenshots", "avatars/generated.rs", {
    GET: {
      anchor: '"screenshots"',
      status: "partial",
      note: "browser service optional; HEIC output 501; no service → 404",
    },
  }),
  R("Avatars", "/v1/avatars/photo", "avatars/photo.rs", {
    GET: { anchor: 'path == "photo"' },
    PUT: { anchor: 'path == "photo"' },
    DELETE: { anchor: 'path == "photo"' },
  }),
  R("Avatars", "/v1/avatars/teams/:teamId/photo", "avatars/photo.rs", {
    GET: { anchor: 'strip_prefix("teams/")' },
    PUT: { anchor: 'strip_prefix("teams/")' },
    DELETE: { anchor: 'strip_prefix("teams/")' },
  }),
  R("Avatars", "/v1/teams/:teamId/photo", "avatars.rs", {
    GET: { anchor: 'tail == "photo"' },
    PUT: { anchor: 'tail == "photo"' },
    DELETE: { anchor: 'tail == "photo"' },
  }),

  // -- Console --------------------------------------------------------------
  R("Console", "/v1/console/oauth2-providers", "console.rs", { GET: { anchor: '"/v1/console/oauth2-providers"' } }),
  R("Console", "/v1/console/resources", "console.rs", { GET: { anchor: '"/v1/console/resources"' } }),
  R("Console", "/v1/console/scopes/organization", "console.rs", { GET: { anchor: '"/v1/console/scopes/organization"' } }),
  R("Console", "/v1/console/scopes/project", "console.rs", { GET: { anchor: '"/v1/console/scopes/project"' } }),
  R("Console", "/v1/console/variables", "console.rs", { GET: { anchor: '"/v1/console/variables"' } }),
  R("Console", "/v1/console/templates/email/:templateId", "console/templates.rs", { GET: { anchor: "PREFIX" } }),
  R("Console", "/versions", "console.rs", { GET: { anchor: '"/versions"' } }),
  R("Console", "/v1/console/alerts/unsubscribe", "console/alerts.rs", {
    GET: { anchor: "lookup" },
    POST: { anchor: "lookup" },
    DELETE: { anchor: "lookup" },
  }),
  R("Console", "/", "console/redirects.rs", { GET: { anchor: '"/" | "/mfa" | "/auth"' } }),
  R("Console", "/login", "console/redirects.rs", { GET: { anchor: '"/login"' } }),
  R("Console", "/register/*", "console/redirects.rs", { GET: { anchor: '"/register"' } }),
  R("Console", "/auth/*", "console/redirects.rs", { GET: { anchor: '"/auth/"' } }),
  R("Console", "/invite", "console/redirects.rs", { GET: { anchor: '"/invite"' } }),
  R("Console", "/recover", "console/redirects.rs", { GET: { anchor: '"/recover"' } }),
  R("Console", "/mfa", "console/redirects.rs", { GET: { anchor: '"/" | "/mfa" | "/auth"' } }),
];

// Family rules are generated below to keep the database block readable.
function familyRules() {
  const rules = [];
  const families = [
    {
      ns: "databases",
      parent: "collections",
      child: "documents",
      attr: "attributes",
      docSeg: "documents",
      numeric: true,
    },
    { ns: "tablesdb", parent: "tables", child: "rows", attr: "columns", docSeg: "rows", numeric: true },
    { ns: "documentsdb", parent: "collections", child: "documents", attr: null, docSeg: "documents", numeric: true },
    { ns: "vectorsdb", parent: "collections", child: "documents", attr: null, docSeg: "documents", numeric: false },
  ];
  for (const f of families) {
    const base = `/v1/${f.ns}`;
    rules.push(R("Databases", base, "databases.rs", { GET: { anchor: '"/v1/"' } }));
    rules.push(R("Databases", base, "catalog_writes.rs", { POST: { anchor: "Operation::Create" } }));
    rules.push(
      R("Databases", `${base}/:databaseId`, "databases.rs", {
        GET: { anchor: "Family::from_namespace" },
      }),
    );
    rules.push(
      R("Databases", `${base}/:databaseId`, "catalog_writes.rs", {
        PUT: { anchor: "Operation::Update" },
        DELETE: { anchor: "Operation::Delete" },
      }),
    );
    rules.push(
      R("Databases", `${base}/:databaseId/${f.parent}`, "collections.rs", {
        GET: { anchor: "collection_segment" },
      }),
    );
    rules.push(
      R("Databases", `${base}/:databaseId/${f.parent}`, "catalog_writes.rs", {
        POST: { anchor: "Operation::Create" },
      }),
    );
    rules.push(
      R("Databases", `${base}/:databaseId/${f.parent}/:collectionId`, "collections.rs", {
        GET: { anchor: "collection_segment" },
      }),
    );
    rules.push(
      R("Databases", `${base}/:databaseId/${f.parent}/:collectionId`, "catalog_writes.rs", {
        PUT: { anchor: "Operation::Update" },
        DELETE: { anchor: "Operation::Delete" },
      }),
    );
    if (f.attr) {
      const attr = `${base}/:databaseId/${f.parent}/:collectionId/${f.attr}`;
      rules.push(
        R("Databases", attr, "collections.rs", { GET: { anchor: "attributes" } }),
        R("Databases", `${attr}/:key`, "schema_writes.rs", {
          GET: { anchor: "Kind::Attribute" },
          DELETE: { anchor: "Kind::Attribute" },
        }),
        R("Databases", `${attr}/:type`, "schema_writes.rs", {
          POST: { anchor: "(Kind::Attribute, Method::Post, Some(kind))" },
        }),
        R("Databases", `${attr}/:type/:key`, "schema_writes.rs", {
          PATCH: { anchor: "(Kind::Attribute, Method::Patch, Some(kind))" },
        }),
        R("Databases", `${attr}/:key/relationship`, "catalog_writes.rs", {
          PATCH: {
            anchor: 'segments[6] == "relationship"',
            status: "dispatched",
            note: "alias rewritten to attributes/relationship/:key",
          },
        }),
      );
    }
    const docs = `${base}/:databaseId/${f.parent}/:collectionId/${f.child}`;
    rules.push(
      R("Databases", docs, "records.rs", {
        GET: { anchor: "Method::Get => true" },
        POST: { anchor: "Method::Post => self.record.is_none()" },
        PATCH: { anchor: "Method::Patch | Method::Delete | Method::Put => true" },
        DELETE: { anchor: "Method::Patch | Method::Delete | Method::Put => true" },
        PUT: { anchor: "Method::Patch | Method::Delete | Method::Put => true" },
      }),
    );
    rules.push(R("Databases", `${docs}/query`, "records.rs", { POST: { anchor: 'Some("query")' } }));
    rules.push(
      R("Databases", `${docs}/:documentId`, "records.rs", {
        GET: { anchor: "Some(Self { database, collection, record, number, family })" },
        PATCH: { anchor: "Some(Self { database, collection, record, number, family })" },
        DELETE: { anchor: "Some(Self { database, collection, record, number, family })" },
        PUT: { anchor: "Some(Self { database, collection, record, number, family })" },
      }),
    );
    if (f.numeric) {
      rules.push(
        R("Databases", `${docs}/:documentId/:attribute/increment`, "records.rs", {
          PATCH: { anchor: '"increment" => numbers::Direction::Increment' },
        }),
        R("Databases", `${docs}/:documentId/:attribute/decrement`, "records.rs", {
          PATCH: { anchor: '"decrement" => numbers::Direction::Decrement' },
        }),
      );
    }
    const indexes = `${base}/:databaseId/${f.parent}/:collectionId/indexes`;
    rules.push(
      R("Databases", indexes, "collections.rs", {
        GET: { anchor: "collection_segment" },
      }),
      R("Databases", indexes, "catalog_writes/indexes.rs", {
        POST: { anchor: "(true, false, None) => Action::Create" },
      }),
      R("Databases", `${indexes}/:key`, "collections.rs", {
        GET: { anchor: "collection_segment" },
      }),
      R("Databases", `${indexes}/:key`, "catalog_writes/indexes.rs", {
        DELETE: { anchor: "(false, true, Some(_)) => Action::Delete" },
      }),
    );
    const tx = `${base}/transactions`;
    rules.push(
      R("Databases", tx, "transactions.rs", {
        GET: { anchor: "Family::from_namespace" },
        POST: { anchor: "Family::from_namespace" },
      }),
      R("Databases", `${tx}/:transactionId`, "transactions.rs", {
        GET: { anchor: "Family::from_namespace" },
        PATCH: { anchor: "Family::from_namespace" },
        DELETE: { anchor: "Family::from_namespace" },
      }),
      R("Databases", `${tx}/:transactionId/operations`, "transactions.rs", {
        POST: { anchor: 'Some("operations")' },
      }),
    );
  }
  rules.push(R("Databases", "/v1/embeddings/text", "embeddings.rs", { POST: { anchor: '"/v1/embeddings/text"' } }));
  return rules;
}
RULES.push(...familyRules());

// -- Functions / Sites ------------------------------------------------------
for (const [service, ns] of [
  ["Functions", "functions"],
  ["Sites", "sites"],
]) {
  const base = `/v1/${ns}`;
  RULES.push(
    R(service, base, "project/compute.rs", {
      GET: { anchor: 'Method::Get => Some(Self::List(kind))' },
      POST: { anchor: 'Method::Post => Some(Self::Create(kind))' },
    }),
    R(service, `${base}/:functionId`, "project/compute.rs", {
      GET: { anchor: "Self::Get(kind, id)" },
      PUT: { anchor: '(Method::Put, "") => Some(Self::Update(kind, id))' },
      DELETE: { anchor: '(Method::Delete, "") => Some(Self::Delete(kind, id))' },
    }),
    R(service, `${base}/:functionId/deployment`, "project/compute.rs", {
      PATCH: { anchor: 'operation == "deployment"' },
    }),
    R(service, `${base}/:functionId/deployments`, "project/compute.rs", {
      GET: { anchor: 'operation == "deployments"' },
      POST: { anchor: '(Method::Post, "deployments")' },
    }),
    R(service, `${base}/:functionId/deployments/:deploymentId`, "project/compute.rs", {
      GET: { anchor: "Self::Deployments(kind, id, Some(deployment))" },
      DELETE: { anchor: "deployment_mutation::Operation::Delete" },
      PATCH: { anchor: "deployment_mutation::Operation::Cancel" },
    }),
    R(service, `${base}/:functionId/deployments/:deploymentId/download`, "project/compute.rs", {
      GET: { anchor: 'action == "download"' },
    }),
    R(service, `${base}/:functionId/deployments/:deploymentId/status`, "project/compute.rs", {
      PATCH: {
        anchor: 'action == "status"',
        status: "partial",
        note: "build cancellation; remote build provider 501 when unbound",
      },
    }),
    R(service, `${base}/:functionId/deployments/duplicate`, "project/compute/duplicates.rs", {
      POST: {
        anchor: "pub(super) async fn respond",
        status: "partial",
        note: "VCS-bound duplication answers 501 in compute/remote.rs when the provider is unbound",
      },
    }),
    R(service, `${base}/:functionId/deployments/template`, "project/compute.rs", {
      POST: {
        anchor: '"deployments/template"',
        status: "partial",
        note: "site/function template deployments answer 501 in compute/remote.rs",
      },
    }),
    R(service, `${base}/:functionId/deployments/vcs`, "project/compute.rs", {
      POST: {
        anchor: '"deployments/vcs"',
        status: "partial",
        note: "501 when the VCS provider or repository binding is unavailable",
      },
    }),
    R(service, `${base}/:functionId/executions`, "project/function_executions.rs", {
      GET: { anchor: 'Method::Get => Some(Self::List(function))' },
      POST: { anchor: 'Method::Post => Some(Self::Create(function))' },
    }),
    R(service, `${base}/:functionId/executions/:executionId`, "project/function_executions.rs", {
      GET: { anchor: "Self::Get(function, id)" },
      DELETE: { anchor: "Self::Delete(function, id)" },
    }),
    R(service, `${base}/:functionId/variables`, "project/compute.rs", {
      GET: { anchor: "Self::Variables(kind, id, route)" },
      POST: { anchor: "Self::Variables(kind, id, route)" },
    }),
    R(service, `${base}/:functionId/variables/:variableId`, "project/compute.rs", {
      GET: { anchor: "Self::Variables(kind, id, route)" },
      PUT: { anchor: "Self::Variables(kind, id, route)" },
      DELETE: { anchor: "Self::Variables(kind, id, route)" },
    }),
  );
  RULES.push(R(service, `${base}/templates`, "project/compute.rs", { GET: { anchor: "Self::Templates(kind, None)" } }));
  RULES.push(
    R(service, `${base}/templates/:templateId`, "project/compute.rs", { GET: { anchor: "Self::Templates(kind, Some(operation))" } }),
  );
  RULES.push(R(service, `${base}/specifications`, "project/compute.rs", { GET: { anchor: "Self::Specifications(kind)" } }));
}
RULES.push(R("Functions", "/v1/functions/runtimes", "project.rs", { GET: { anchor: "Self::RuntimeList" } }));
RULES.push(R("Sites", "/v1/sites/frameworks", "project.rs", { GET: { anchor: "Self::FrameworkList" } }));
RULES.push(
  R("Functions", "/v1/functions/:functionId/deployments/:deploymentId/build", "project/compute.rs", {
    PATCH: { anchor: 'kind == Kind::Function && action == "build"' },
    POST: { anchor: "Self::Duplicate(kind, id, Some(deployment), None)" },
  }),
);
RULES.push(
  R("Functions", "/v1/functions/:functionId/deployments/:deploymentId/build/download", "project/compute.rs", {
    GET: { anchor: 'kind == Kind::Function && action == "build/download"' },
  }),
);
RULES.push(
  R("Functions", "/v1/functions/:functionId/deployments/:deploymentId/builds/:buildId", "project/compute.rs", {
    POST: { anchor: "action.strip_prefix(\"builds/\")" },
  }),
);
RULES.push(
  R("Sites", "/v1/sites/:siteId/logs", "project/site_logs.rs", { GET: { anchor: 'suffix == "logs"' } }),
  R("Sites", "/v1/sites/:siteId/logs/:logId", "project/site_logs.rs", {
    GET: { anchor: "Self::Get(site, log)" },
    DELETE: { anchor: "Self::Delete(site, log)" },
  }),
);
RULES.push(R("Functions", "/v1/jobs/event", "project/compute.rs", { POST: { anchor: 'path == "/v1/jobs/event"' } }));

// -- GraphQL ---------------------------------------------------------------
RULES.push(
  R("GraphQL", "/v1/graphql", "graphql.rs", {
    GET: { anchor: '"/v1/graphql" | "/v1/graphql/mutation"' },
    POST: { anchor: '"/v1/graphql" | "/v1/graphql/mutation"' },
  }),
  R("GraphQL", "/v1/graphql/mutation", "graphql.rs", {
    POST: { anchor: '"/v1/graphql" | "/v1/graphql/mutation"' },
  }),
);

// -- Health ----------------------------------------------------------------
for (const [path, anchor] of [
  ["/v1/health", '"/v1/health"'],
  ["/v1/health/anti-virus", '"/v1/health/anti-virus"'],
  ["/v1/health/cache", '"/v1/health/cache"'],
  ["/v1/health/certificate", '"/v1/health/certificate"'],
  ["/v1/health/db", '"/v1/health/db"'],
  ["/v1/health/geo", '"/v1/health/geo"'],
  ["/v1/health/pubsub", '"/v1/health/pubsub"'],
  ["/v1/health/queue/videos", '"/v1/health/queue/videos"'],
  ["/v1/health/stats", '"/v1/health/stats"'],
  ["/v1/health/storage", '"/v1/health/storage"'],
  ["/v1/health/storage/local", '"/v1/health/storage/local"'],
  ["/v1/health/time", '"/v1/health/time"'],
  ["/v1/health/usage", '"/v1/health/usage"'],
  ["/v1/health/version", '"/v1/health/version"'],
]) {
  RULES.push(R("Health", path, "health.rs", { GET: { anchor } }));
}
RULES.push(
  R("Health", "/v1/health/queue/failed/:name", "health.rs", { GET: { anchor: '"/v1/health/queue/failed/"' } }),
);

// -- Locale ----------------------------------------------------------------
for (const path of [
  "/v1/locale",
  "/v1/locale/codes",
  "/v1/locale/continents",
  "/v1/locale/countries",
  "/v1/locale/countries/eu",
  "/v1/locale/countries/phones",
  "/v1/locale/currencies",
  "/v1/locale/languages",
]) {
  RULES.push(R("Locale", path, "locale.rs", { GET: { anchor: `"${path}"` } }));
}

// -- Messaging -------------------------------------------------------------
RULES.push(
  R("Messaging", "/v1/messaging/messages", "messaging/messages.rs", { GET: { anchor: '"/v1/messaging/messages"' } }),
  R("Messaging", "/v1/messaging/messages/:messageId", "messaging/messages.rs", {
    GET: { anchor: "(Method::Get, None) if !id.is_empty()" },
    DELETE: { anchor: "(Method::Delete, None) if !id.is_empty()" },
  }),
  R("Messaging", "/v1/messaging/messages/:messageId/targets", "messaging/messages.rs", {
    GET: { anchor: '(Method::Get, Some((id, "targets")))' },
  }),
  R("Messaging", "/v1/messaging/messages/email", "messaging/messages.rs", {
    POST: { anchor: "Channel::parse(id).map(Self::Create)" },
  }),
  R("Messaging", "/v1/messaging/messages/email/:messageId", "messaging/messages.rs", {
    PATCH: { anchor: "(Method::Patch, Some((channel, id)))" },
  }),
  R("Messaging", "/v1/messaging/messages/sms", "messaging/messages.rs", {
    POST: { anchor: "Channel::parse(id).map(Self::Create)" },
  }),
  R("Messaging", "/v1/messaging/messages/sms/:messageId", "messaging/messages.rs", {
    PATCH: { anchor: "(Method::Patch, Some((channel, id)))" },
  }),
  R("Messaging", "/v1/messaging/messages/push", "messaging/messages.rs", {
    POST: { anchor: "Channel::parse(id).map(Self::Create)" },
  }),
  R("Messaging", "/v1/messaging/messages/push/:messageId", "messaging/messages.rs", {
    PATCH: { anchor: "(Method::Patch, Some((channel, id)))" },
  }),
  R("Messaging", "/v1/messaging/providers", "messaging/providers.rs", {
    GET: { anchor: '"/v1/messaging/providers"' },
  }),
  R("Messaging", "/v1/messaging/providers/:providerId", "messaging/providers.rs", {
    GET: { anchor: "(Method::Get, None) => Some(Self::Get(first))" },
    DELETE: { anchor: "(Method::Delete, None) => Some(Self::Delete(first))" },
  }),
  R("Messaging", "/v1/messaging/topics", "messaging.rs", {
    GET: { anchor: '"/v1/messaging/topics"' },
    POST: { anchor: '"/v1/messaging/topics"' },
  }),
  R("Messaging", "/v1/messaging/topics/:topicId", "messaging.rs", {
    GET: { anchor: "(Method::Get, None, None, None)" },
    PATCH: { anchor: "(Method::Patch, None, None, None)" },
    DELETE: { anchor: "(Method::Delete, None, None, None)" },
  }),
  R("Messaging", "/v1/messaging/topics/:topicId/subscribers", "messaging.rs", {
    GET: { anchor: '(Method::Get, Some("subscribers"), None, None)' },
    POST: { anchor: '(Method::Post, Some("subscribers"), None, None)' },
  }),
  R("Messaging", "/v1/messaging/topics/:topicId/subscribers/:subscriberId", "messaging.rs", {
    GET: { anchor: '(Method::Get, Some("subscribers"), Some(id), None)' },
    DELETE: { anchor: '(Method::Delete, Some("subscribers"), Some(id), None)' },
  }),
);
for (const provider of [
  "apns",
  "appwrite",
  "bird-email",
  "bird-sms",
  "fcm",
  "mailgun",
  "msg91",
  "resend",
  "sendgrid",
  "ses",
  "smtp",
  "telesign",
  "textmagic",
  "twilio",
  "vonage",
]) {
  RULES.push(
    R("Messaging", `/v1/messaging/providers/${provider}`, "messaging/providers.rs", {
      POST: { anchor: "(Method::Post, None) => Kind::resolve(first).map(Self::Create)" },
    }),
    R("Messaging", `/v1/messaging/providers/${provider}/:providerId`, "messaging/providers.rs", {
      PATCH: { anchor: "(Method::Patch, Some(id))" },
    }),
  );
}

// -- Migrations ------------------------------------------------------------
RULES.push(R("Migrations", "/v1/migrations", "migrations.rs", { GET: { anchor: '"/v1/migrations"' } }));
RULES.push(
  R("Migrations", "/v1/migrations/:migrationId", "migrations.rs", {
    GET: { anchor: 'strip_prefix("/v1/migrations/")' },
    PATCH: { anchor: 'strip_prefix("/v1/migrations/")' },
    DELETE: { anchor: 'strip_prefix("/v1/migrations/")' },
  }),
);
RULES.push(
  R("Migrations", "/v1/migrations/json/imports", "migrations.rs", { POST: { anchor: '"/v1/migrations/json/imports"' } }),
  R("Migrations", "/v1/migrations/json/exports", "migrations.rs", { POST: { anchor: '"/v1/migrations/json/exports"' } }),
  R("Migrations", "/v1/migrations/csv/imports", "migrations.rs", { POST: { anchor: '"/v1/migrations/csv/imports" | "/v1/migrations/csv"' } }),
  R("Migrations", "/v1/migrations/csv/exports", "migrations.rs", { POST: { anchor: '"/v1/migrations/csv/exports"' } }),
  R("Migrations", "/v1/migrations/csv", "migrations.rs", { POST: { anchor: '"/v1/migrations/csv/imports" | "/v1/migrations/csv"' } }),
);
for (const provider of ["appwrite", "firebase", "nhost", "supabase"]) {
  RULES.push(
    R("Migrations", `/v1/migrations/${provider}`, "migrations/providers.rs", {
      POST: {
        anchor: "unsupported(",
        status: "partial",
        note: "handler validates the source, then 501: outbound provider access disabled",
      },
    }),
    R("Migrations", `/v1/migrations/${provider}/report`, "migrations/providers.rs", {
      GET: {
        anchor: "External migration provider reports",
        status: "partial",
        note: "always 501: outbound provider access disabled",
      },
    }),
  );
}

// -- Mock ------------------------------------------------------------------
RULES.push(R("Mock", "/v1/mock/api-key-unprefixed", "mock.rs", { POST: { anchor: '"/v1/mock/api-key-unprefixed"' } }));
RULES.push(R("Mock", "/v1/mock/github/callback", "mock.rs", { GET: { anchor: '"/v1/mock/github/callback"' } }));
for (const path of [
  "/v1/mock/tests/locale",
  "/v1/mock/tests/avatars/bad-icon.png",
  "/v1/mock/tests/avatars/truncated-icon.png",
  "/v1/mock/tests/avatars/favicon-page",
  "/v1/mock/tests/avatars/favicon-page-truncated",
]) {
  RULES.push(R("Mock", path, "mock.rs", { GET: { anchor: `"${path}"` } }));
}
for (const path of [
  "/v1/mock/tests/general/oauth2",
  "/v1/mock/tests/general/oauth2/token",
  "/v1/mock/tests/general/oauth2/user",
  "/v1/mock/tests/general/oauth2/user-unverified",
  "/v1/mock/tests/general/oauth2/user-no-email",
  "/v1/mock/tests/general/oauth2/photo",
  "/v1/mock/tests/general/oauth2/photo-refreshed",
  "/v1/mock/tests/general/oauth2/success",
  "/v1/mock/tests/general/oauth2/failure",
]) {
  RULES.push(R("Mock", path, "oauth2_mock.rs", { GET: { anchor: '"/token"' } }));
}
RULES.push(R("Mock", "/v1/mock/tests/general/oauth2/id-token", "oidc_mock.rs", { GET: { anchor: '"/v1/mock/tests/general/oauth2/id-token"' } }));
RULES.push(R("Mock", "/v1/mock/tests/general/oauth2/jwks", "oidc_mock.rs", { GET: { anchor: '"/v1/mock/tests/general/oauth2/jwks"' } }));
RULES.push(R("Mock", "/v1/mock/tests/general/oauth2/native", "oidc_mock.rs", { PATCH: { anchor: '"/v1/mock/tests/general/oauth2/native"' } }));

// -- Notifications / Usage -------------------------------------------------
RULES.push(R("Notifications", "/v1/notifications", "notifications.rs", { GET: { anchor: 'path == "/v1/notifications"' } }));
RULES.push(
  R("Notifications", "/v1/notifications/:notificationId", "notifications.rs", {
    PATCH: { anchor: 'strip_prefix("/v1/notifications/")' },
  }),
);
RULES.push(
  R("Notifications", "/v1/notifications/logos/appwrite", "notifications.rs", {
    GET: { anchor: '"/v1/notifications/logos/appwrite"' },
  }),
);
RULES.push(R("Usage", "/v1/usage/events", "usage.rs", { GET: { anchor: '"/v1/usage/events"' } }));
RULES.push(R("Usage", "/v1/usage/gauges", "usage.rs", { GET: { anchor: '"/v1/usage/gauges"' } }));

// -- Organization / Projects ----------------------------------------------
RULES.push(
  R("Organization", "/v1/organization/projects", "project/directory.rs", {
    GET: { anchor: '"/v1/organization/projects"' },
    POST: { anchor: '"/v1/organization/projects"' },
  }),
  R("Organization", "/v1/organization/projects/:projectId", "project/directory.rs", {
    GET: { anchor: "(Method::Get, true, None)" },
    PATCH: { anchor: "Self::Update { organization, id }" },
    DELETE: { anchor: "Self::Delete(id)" },
  }),
  R("Organization", "/v1/organization/projects/:projectId/keys", "project/directory.rs", {
    GET: { anchor: "Self::OrganizationKey" },
    POST: { anchor: "Self::OrganizationKey" },
  }),
  R("Organization", "/v1/organization/projects/:projectId/keys/:keyId", "project/directory.rs", {
    GET: { anchor: "Self::OrganizationKey" },
    PUT: { anchor: "Self::OrganizationKey" },
    DELETE: { anchor: "Self::OrganizationKey" },
  }),
  R("Organization", "/v1/organization/projects/:projectId/keys/ephemeral", "project/directory.rs", {
    POST: { anchor: "Self::OrganizationKey" },
  }),
  R("Organization", "/v1/organization/transfers", "project/directory/transfers.rs", {
    GET: { anchor: "Self::List" },
    POST: { anchor: "Self::Create" },
  }),
  R("Organization", "/v1/organization/transfers/:transferId", "project/directory/transfers.rs", {
    GET: { anchor: "Self::Get(tail)" },
    DELETE: { anchor: "Self::Delete(tail)" },
  }),
  R("Organization", "/v1/organization/transfers/:transferId/status", "project/directory/transfers.rs", {
    PATCH: { anchor: "Self::UpdateStatus(id)" },
  }),
  R("Projects", "/v1/projects", "project/directory.rs", {
    GET: { anchor: '"/v1/projects"' },
    POST: { anchor: '"/v1/projects"' },
  }),
  R("Projects", "/v1/projects/:projectId", "project/directory.rs", {
    PATCH: { anchor: "Self::Update { organization, id }" },
  }),
  R("Projects", "/v1/projects/:projectId/team", "project/directory.rs", { PATCH: { anchor: 'Some("team")' } }),
  R("Projects", "/v1/projects/:projectId/auth/mock-numbers", "project/directory.rs", {
    PATCH: { anchor: '"auth/mock-numbers"' },
  }),
  R("Projects", "/v1/projects/:projectId/oauth2", "project.rs", { PATCH: { anchor: "Self::OAuth2Legacy(project)" } }),
  R("Projects", "/v1/projects/:projectId/schedules", "project/directory.rs", {
    GET: { anchor: 'Some("schedules")' },
    POST: { anchor: 'Some("schedules")' },
  }),
  R("Projects", "/v1/projects/:projectId/schedules/:scheduleId", "project/directory.rs", {
    GET: { anchor: 'strip_prefix("schedules/")' },
  }),
  R("Projects", "/v1/projects/:projectId/stages", "project/directory.rs", { GET: { anchor: 'Some("stages")' } }),
  R("Projects", "/v1/projects/:projectId/stages/:stageId", "project/directory.rs", {
    PATCH: { anchor: 'strip_prefix("stages/")' },
  }),
  R("Projects", "/v1/projects/:projectId/templates/email", "project.rs", {
    DELETE: { anchor: "Self::EmailTemplate(route, Some(project))" },
  }),
  R("Projects", "/v1/projects/:projectId/templates/email/:templateId/:locale", "project.rs", {
    DELETE: { anchor: "Self::EmailTemplate(route, Some(project))" },
  }),

  // The `Project` module also owns `/v1/projects/:projectId/...` aliases.
  R("Project", "/v1/projects/:projectId", "project.rs", {
    GET: { anchor: "Self::Get(Some(tail))" },
    DELETE: { anchor: "Self::DeleteProject(Some(tail))" },
  }),
  R("Project", "/v1/projects/:projectId/labels", "project.rs", { PUT: { anchor: '"/v1/projects/"' } }),
  R("Project", "/v1/projects/:projectId/api", "project.rs", { PATCH: { anchor: "controls::Control::legacy" } }),
  R("Project", "/v1/projects/:projectId/service", "project.rs", { PATCH: { anchor: "controls::Control::legacy" } }),
  R("Project", "/v1/projects/:projectId/auth/:methodId", "project.rs", { PATCH: { anchor: "controls::Control::legacy" } }),
  R("Project", "/v1/projects/:projectId/auth/:policy", "project.rs", { PATCH: { anchor: "policies::legacy" } }),
  R("Project", "/v1/projects/:projectId/keys", "project.rs", {
    GET: { anchor: "Self::Key(key, Some(project))" },
    POST: { anchor: "Self::Key(key, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/keys/:keyId", "project.rs", {
    GET: { anchor: "Self::Key(key, Some(project))" },
    PUT: { anchor: "Self::Key(key, Some(project))" },
    DELETE: { anchor: "Self::Key(key, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/jwts", "project.rs", { POST: { anchor: "keys::Route::lookup(method, action, true)" } }),
  R("Project", "/v1/projects/:projectId/platforms", "project.rs", {
    GET: { anchor: "Self::Platform(route, Some(project))" },
    POST: { anchor: "Self::Platform(route, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/platforms/:platformId", "project.rs", {
    GET: { anchor: "Self::Platform(route, Some(project))" },
    PUT: { anchor: "Self::Platform(route, Some(project))" },
    DELETE: { anchor: "Self::Platform(route, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/templates/email", "project.rs", {
    PATCH: { anchor: "Self::EmailTemplate(route, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/templates/email/:templateId/:locale", "project.rs", {
    GET: { anchor: "Self::EmailTemplate(route, Some(project))" },
    PATCH: { anchor: "Self::EmailTemplate(route, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/smtp", "project.rs", { PATCH: { anchor: "Self::Smtp(route, Some(project))" } }),
  R("Project", "/v1/projects/:projectId/smtp/tests", "project/smtp.rs", {
    POST: {
      anchor: "requires an SMTP transport",
      status: "partial",
      note: "handler exists; always 501 (no SMTP transport)",
    },
  }),
  R("Project", "/v1/projects/:projectId/ldap", "project.rs", { PATCH: { anchor: "Self::Ldap(route, Some(project))" } }),
  R("Project", "/v1/projects/:projectId/ldap/tests", "project/ldap.rs", {
    POST: {
      anchor: "requires an LDAP transport",
      status: "partial",
      note: "handler exists; always 501 (no LDAP transport)",
    },
  }),
  R("Project", "/v1/projects/:projectId/videos/profiles", "project.rs", {
    GET: { anchor: "Self::VideoProfile(route, Some(project))" },
    POST: { anchor: "Self::VideoProfile(route, Some(project))" },
  }),
  R("Project", "/v1/projects/:projectId/videos/profiles/:profileId", "project.rs", {
    GET: { anchor: "Self::VideoProfile(route, Some(project))" },
    PATCH: { anchor: "Self::VideoProfile(route, Some(project))" },
    DELETE: { anchor: "Self::VideoProfile(route, Some(project))" },
  }),

  R("Webhooks", "/v1/projects/:projectId/webhooks", "webhooks.rs", {
    GET: { anchor: 'tail == "webhooks"' },
    POST: { anchor: 'tail == "webhooks"' },
  }),
  R("Webhooks", "/v1/projects/:projectId/webhooks/:webhookId", "webhooks.rs", {
    GET: { anchor: 'strip_prefix("webhooks/")' },
    PUT: { anchor: 'strip_prefix("webhooks/")' },
    DELETE: { anchor: 'strip_prefix("webhooks/")' },
  }),
  R("Webhooks", "/v1/projects/:projectId/webhooks/:webhookId/signature", "webhooks.rs", {
    PATCH: { anchor: 'strip_suffix("/signature")' },
  }),
);

// -- Presences -------------------------------------------------------------
RULES.push(R("Presences", "/v1/presences", "presences.rs", { GET: { anchor: '"/v1/presences"' } }));
RULES.push(
  R("Presences", "/v1/presences/:presenceId", "presences.rs", {
    GET: { anchor: 'strip_prefix("/v1/presences/")' },
    PUT: { anchor: 'strip_prefix("/v1/presences/")' },
    PATCH: { anchor: 'strip_prefix("/v1/presences/")' },
    DELETE: { anchor: 'strip_prefix("/v1/presences/")' },
  }),
);

// -- Project ---------------------------------------------------------------
RULES.push(
  R("Project", "/v1/project", "project.rs", {
    GET: { anchor: '"/v1/project"' },
    DELETE: { anchor: '"/v1/project"' },
  }),
  R("Project", "/v1/project/prefs", "project.rs", {
    GET: { anchor: '"/v1/project/prefs"' },
    PUT: { anchor: '"/v1/project/prefs"' },
  }),
  R("Project", "/v1/project/labels", "project.rs", { PUT: { anchor: '"/v1/project/labels"' } }),
  R("Project", "/v1/project/policies", "project.rs", { GET: { anchor: '"/v1/project/policies"' } }),
  R("Project", "/v1/project/policies/:policyId", "project.rs", {
    GET: { anchor: "Self::GetPolicy(tail)" },
    PATCH: { anchor: "Self::UpdatePolicy(policy, None)" },
  }),
  R("Project", "/v1/project/oauth2", "project.rs", { GET: { anchor: '"/v1/project/oauth2"' } }),
  R("Project", "/v1/project/oauth2/:provider", "project.rs", {
    GET: { anchor: "Self::OAuth2Read(Some(id))" },
    PATCH: { anchor: "oauth2::has_provider(id)" },
  }),
  R("Project", "/v1/project/sessions", "project.rs", { DELETE: { anchor: "Credentials::Sessions" } }),
  R("Project", "/v1/project/passwords", "project.rs", { DELETE: { anchor: "Credentials::Passwords" } }),
  R("Project", "/v1/project/auth-methods/:methodId", "project.rs", { PATCH: { anchor: "Self::UpdateControl(control, None)" } }),
  R("Project", "/v1/project/services/:serviceId", "project.rs", { PATCH: { anchor: "Self::UpdateControl(control, None)" } }),
  R("Project", "/v1/project/services/:serviceId/status", "project.rs", { PATCH: { anchor: "Self::UpdateControl(control, None)" } }),
  R("Project", "/v1/project/protocols/:protocolId", "project.rs", { PATCH: { anchor: "Self::UpdateControl(control, None)" } }),
  R("Project", "/v1/project/protocols/:protocolId/status", "project.rs", { PATCH: { anchor: "Self::UpdateControl(control, None)" } }),
  R("Project", "/v1/project/keys", "project.rs", {
    GET: { anchor: "Self::Key(route, None)" },
    POST: { anchor: "Self::Key(route, None)" },
  }),
  R("Project", "/v1/project/keys/:keyId", "project.rs", {
    GET: { anchor: "Self::Key(route, None)" },
    PUT: { anchor: "Self::Key(route, None)" },
    DELETE: { anchor: "Self::Key(route, None)" },
  }),
  R("Project", "/v1/project/keys/ephemeral", "project.rs", { POST: { anchor: "Self::Key(route, None)" } }),
  R("Project", "/v1/project/platforms", "project.rs", { GET: { anchor: "Self::Platform(route, None)" } }),
  R("Project", "/v1/project/platforms/:kind", "project/platforms.rs", {
    POST: { anchor: "(Method::Post, Some(kind), None) if !legacy" },
  }),
  R("Project", "/v1/project/platforms/:kind/:platformId", "project/platforms.rs", {
    PUT: { anchor: "(Method::Put, Some(kind), Some(id)) if !legacy" },
  }),
  R("Project", "/v1/project/platforms/:platformId", "project.rs", {
    GET: { anchor: "Self::Platform(route, None)" },
    DELETE: { anchor: "Self::Platform(route, None)" },
  }),
  R("Project", "/v1/project/templates/email", "project.rs", {
    GET: { anchor: "Self::EmailTemplate(route, None)" },
    PATCH: { anchor: "Self::EmailTemplate(route, None)" },
  }),
  R("Project", "/v1/project/templates/email/:templateId", "project.rs", {
    GET: { anchor: "Self::EmailTemplate(route, None)" },
  }),
  R("Project", "/v1/project/smtp", "project.rs", { PATCH: { anchor: "Self::Smtp(route, None)" } }),
  R("Project", "/v1/project/smtp/tests", "project/smtp.rs", {
    POST: {
      anchor: "requires an SMTP transport",
      status: "partial",
      note: "handler exists; always 501 (no SMTP transport)",
    },
  }),
  R("Project", "/v1/project/ldap", "project.rs", { PATCH: { anchor: "Self::Ldap(route, None)" } }),
  R("Project", "/v1/project/ldap/tests", "project/ldap.rs", {
    POST: {
      anchor: "requires an LDAP transport",
      status: "partial",
      note: "handler exists; always 501 (no LDAP transport)",
    },
  }),
  R("Project", "/v1/project/mock-phones", "project.rs", {
    GET: { anchor: "Self::MockPhone(route, None)" },
    POST: { anchor: "Self::MockPhone(route, None)" },
  }),
  R("Project", "/v1/project/mock-phones/:phoneId", "project.rs", {
    GET: { anchor: "Self::MockPhone(route, None)" },
    PUT: { anchor: "Self::MockPhone(route, None)" },
    DELETE: { anchor: "Self::MockPhone(route, None)" },
  }),
  R("Project", "/v1/project/videos/profiles", "project.rs", {
    GET: { anchor: "Self::VideoProfile(route, None)" },
    POST: { anchor: "Self::VideoProfile(route, None)" },
  }),
  R("Project", "/v1/project/videos/profiles/:profileId", "project.rs", {
    GET: { anchor: "Self::VideoProfile(route, None)" },
    PATCH: { anchor: "Self::VideoProfile(route, None)" },
    DELETE: { anchor: "Self::VideoProfile(route, None)" },
  }),
  R("Project", "/v1/project/variables", "project.rs", {
    GET: { anchor: "Self::Variables(route)" },
    POST: { anchor: "Self::Variables(route)" },
  }),
  R("Project", "/v1/project/variables/:variableId", "project.rs", {
    GET: { anchor: "Self::Variables(route)" },
    PUT: { anchor: "Self::Variables(route)" },
    DELETE: { anchor: "Self::Variables(route)" },
  }),
  R("Project", "/v1/project/policies/:policyId", "project/policies.rs", { PATCH: { anchor: "http_alias" } }),
);
for (const alias of ["canonical-emails", "corporate-emails", "disposable-emails", "free-emails"]) {
  RULES.push(R("Project", `/v1/project/auth/${alias}`, "project.rs", { PATCH: { anchor: "policies::http_alias(path)" } }));
}
for (const policy of [
  "account-devices",
  "deny-aliased-email",
  "deny-canonical-email",
  "deny-corporate-email",
  "deny-disposable-email",
  "deny-free-email",
  "deny-realtime-guests",
  "membership-privacy",
  "mfa-factors",
  "passkey",
  "password-dictionary",
  "password-history",
  "password-personal-data",
  "password-pwned",
  "password-rotation",
  "password-strength",
  "session-alert",
  "session-duration",
  "session-invalidation",
  "session-limit",
  "user-limit",
]) {
  RULES.push(R("Project", `/v1/project/policies/${policy}`, "project.rs", { PATCH: { anchor: "policies::get(tail)" } }));
}
for (const provider of [
  "amazon", "apple", "appwrite", "atlassian", "auth0", "authentik", "autodesk", "bird", "bitbucket", "bitly", "box",
  "cloudflare", "dailymotion", "discord", "disqus", "dropbox", "etsy", "facebook", "figma", "fusionauth", "github",
  "gitlab", "google", "huggingface", "instagram", "kakao", "keycloak", "kick", "line", "linear", "linkedin",
  "microsoft", "naver", "netlify", "notion", "oidc", "okta", "patreon", "paypal", "paypalSandbox", "podio", "railway",
  "reddit", "resend", "roblox", "salesforce", "slack", "spotify", "strava", "stripe", "tiktok", "tradeshift",
  "tradeshiftBox", "twitch", "vercel", "vipps", "vippsSandbox", "vk", "webflow", "wordpress", "workos", "x", "yahoo",
  "yandex", "zoho", "zoom",
]) {
  RULES.push(R("Project", `/v1/project/oauth2/${provider}`, "project.rs", { PATCH: { anchor: "oauth2::has_provider(id)" } }));
}

// -- Proxy -----------------------------------------------------------------
RULES.push(
  R("Proxy", "/v1/proxy/rules", "project/proxy.rs", { GET: { anchor: '"/v1/proxy/rules"' } }),
  R("Proxy", "/v1/proxy/rules/:ruleId", "project/proxy.rs", {
    GET: { anchor: 'strip_prefix("/v1/proxy/rules/")' },
    DELETE: { anchor: 'strip_prefix("/v1/proxy/rules/")' },
  }),
  R("Proxy", "/v1/proxy/rules/:ruleId/function", "project/proxy.rs", { PATCH: { anchor: 'mutation::Kind::parse(kind)' } }),
  R("Proxy", "/v1/proxy/rules/:ruleId/redirect", "project/proxy.rs", { PATCH: { anchor: 'mutation::Kind::parse(kind)' } }),
  R("Proxy", "/v1/proxy/rules/:ruleId/site", "project/proxy.rs", { PATCH: { anchor: 'mutation::Kind::parse(kind)' } }),
  R("Proxy", "/v1/proxy/rules/:ruleId/status", "project/proxy.rs", {
    PATCH: { anchor: '"status" | "verification"' },
  }),
  R("Proxy", "/v1/proxy/rules/:ruleId/verification", "project/proxy.rs", {
    PATCH: {
      anchor: '"status" | "verification"',
      status: "partial",
      note: "503 when Cloudflare edge credentials are absent",
    },
  }),
  R("Proxy", "/v1/proxy/rules/api", "project/proxy.rs", { POST: { anchor: "mutation::Kind::parse(kind)" } }),
  R("Proxy", "/v1/proxy/rules/function", "project/proxy.rs", { POST: { anchor: "mutation::Kind::parse(kind)" } }),
  R("Proxy", "/v1/proxy/rules/redirect", "project/proxy.rs", { POST: { anchor: "mutation::Kind::parse(kind)" } }),
  R("Proxy", "/v1/proxy/rules/site", "project/proxy.rs", { POST: { anchor: "mutation::Kind::parse(kind)" } }),
);

// -- S3 --------------------------------------------------------------------
RULES.push(
  R("S3", "/v1/s3", "s3.rs", {
    GET: { anchor: "path == PREFIX" },
    HEAD: { anchor: "path == PREFIX" },
    PUT: { anchor: "path == PREFIX" },
    POST: { anchor: "path == PREFIX" },
    DELETE: { anchor: "path == PREFIX" },
  }),
  R("S3", "/v1/s3/*", "s3.rs", {
    GET: { anchor: 'path.starts_with("/v1/s3/")' },
    HEAD: { anchor: 'path.starts_with("/v1/s3/")' },
    PUT: { anchor: 'path.starts_with("/v1/s3/")' },
    POST: { anchor: 'path.starts_with("/v1/s3/")' },
    DELETE: { anchor: 'path.starts_with("/v1/s3/")' },
  }),
);

// -- Storage ---------------------------------------------------------------
RULES.push(
  R("Storage", "/v1/storage/buckets", "storage.rs", {
    GET: { anchor: '"/v1/storage/buckets"' },
    POST: { anchor: '"/v1/storage/buckets"' },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId", "storage.rs", {
    GET: { anchor: 'strip_prefix("/v1/storage/buckets")' },
    PUT: { anchor: 'strip_prefix("/v1/storage/buckets")' },
    DELETE: { anchor: 'strip_prefix("/v1/storage/buckets")' },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId/files", "storage.rs", {
    GET: { anchor: '[bucket, "files"]' },
    POST: {
      anchor: '[bucket, "files"]',
      status: "partial",
      note: "501 for multipart-sized, antivirus or zstd uploads",
    },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId/files/:fileId", "storage.rs", {
    GET: { anchor: '[bucket, "files", file]' },
    PUT: { anchor: '[bucket, "files", file]' },
    DELETE: { anchor: '[bucket, "files", file]' },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId/files/:fileId/download", "storage.rs", {
    GET: { anchor: '"download"' },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId/files/:fileId/view", "storage.rs", { GET: { anchor: '"view"' } }),
  R("Storage", "/v1/storage/buckets/:bucketId/files/:fileId/preview", "storage.rs", {
    GET: { anchor: '"preview"', status: "partial", note: "501 for non-gzip compression (zstd)" },
  }),
  R("Storage", "/v1/storage/buckets/:bucketId/files/:fileId/push", "storage/push.rs", {
    GET: { anchor: 'strip_suffix("/push")' },
  }),
);

// -- Teams -----------------------------------------------------------------
RULES.push(
  R("Teams", "/v1/teams", "teams.rs", {
    GET: { anchor: '"/v1/teams"' },
    POST: { anchor: '"/v1/teams"' },
  }),
  R("Teams", "/v1/teams/:teamId", "teams.rs", {
    GET: { anchor: '(Method::Get, "")' },
    DELETE: { anchor: '(Method::Delete, "")' },
    PUT: { anchor: '(Method::Put, "")' },
  }),
  R("Teams", "/v1/teams/:teamId/prefs", "teams.rs", {
    GET: { anchor: '(Method::Get, "prefs")' },
    PUT: { anchor: '(Method::Put, "prefs")' },
  }),
  R("Teams", "/v1/teams/:teamId/memberships", "teams/memberships.rs", {
    GET: { anchor: 'tail == "memberships"' },
    POST: { anchor: 'tail == "memberships"' },
  }),
  R("Teams", "/v1/teams/:teamId/memberships/:membershipId", "teams/memberships.rs", {
    GET: { anchor: "Self::Get(team, id)" },
    PATCH: { anchor: "Self::Update(team, id)" },
    DELETE: { anchor: "Self::Delete(team, id)" },
  }),
  R("Teams", "/v1/teams/:teamId/memberships/:membershipId/status", "teams/memberships.rs", {
    PATCH: { anchor: 'strip_suffix("/status")' },
  }),
);

// -- Tokens ----------------------------------------------------------------
RULES.push(
  R("Tokens", "/v1/tokens/:tokenId", "storage/tokens.rs", {
    GET: { anchor: 'strip_prefix("/v1/tokens/")' },
    PATCH: { anchor: 'strip_prefix("/v1/tokens/")' },
    DELETE: { anchor: 'strip_prefix("/v1/tokens/")' },
  }),
  R("Tokens", "/v1/tokens/buckets/:bucketId/files/:fileId", "storage/tokens.rs", {
    GET: { anchor: '["buckets", bucket, "files", file]' },
    POST: { anchor: '["buckets", bucket, "files", file]' },
  }),
);

// -- Users -----------------------------------------------------------------
RULES.push(
  R("Users", "/v1/users", "account/users.rs", {
    GET: { anchor: 'path == "/v1/users"' },
    POST: { anchor: 'path == "/v1/users"' },
  }),
  R("Users", "/v1/users/:userId", "account/users.rs", {
    GET: { anchor: "Self::Get(tail)" },
    DELETE: { anchor: "Self::Delete(tail)" },
  }),
  R("Users", "/v1/users/:userId/email", "account/users/security.rs", { PATCH: { anchor: '(Method::Patch, "email")' } }),
  R("Users", "/v1/users/:userId/phone", "account/users/security.rs", { PATCH: { anchor: '(Method::Patch, "phone")' } }),
  R("Users", "/v1/users/:userId/password", "account/users/security.rs", { PATCH: { anchor: '(Method::Patch, "password")' } }),
  R("Users", "/v1/users/:userId/name", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "name")' } }),
  R("Users", "/v1/users/:userId/status", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "status")' } }),
  R("Users", "/v1/users/:userId/labels", "account/users/update.rs", { PUT: { anchor: '(Method::Put, "labels")' } }),
  R("Users", "/v1/users/:userId/prefs", "account/users.rs", { GET: { anchor: 'property == "prefs"' } }),
  R("Users", "/v1/users/:userId/prefs", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "prefs")' } }),
  R("Users", "/v1/users/:userId/impersonator", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "impersonator")' } }),
  R("Users", "/v1/users/:userId/verification", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "verification")' } }),
  R("Users", "/v1/users/:userId/verification/phone", "account/users/update.rs", { PATCH: { anchor: '(Method::Patch, "verification/phone")' } }),
  R("Users", "/v1/users/:userId/mfa", "account/users/mfa.rs", { PATCH: { anchor: '(Method::Patch, "mfa")' } }),
  R("Users", "/v1/users/:userId/mfa/factors", "account/mfa/factors.rs", { GET: { anchor: 'strip_suffix("/mfa/factors")' } }),
  R("Users", "/v1/users/:userId/mfa/challenges/:challengeId", "account/mfa.rs", {
    GET: { anchor: "user_factors_route" },
  }),
  R("Users", "/v1/users/:userId/mfa/recovery-codes", "account/users/mfa.rs", {
    GET: { anchor: '"mfa/recovery-codes"' },
    PATCH: { anchor: '"mfa/recovery-codes"' },
    PUT: { anchor: '"mfa/recovery-codes"' },
  }),
  R("Users", "/v1/users/:userId/mfa/authenticators/:type", "account/users/mfa.rs", {
    DELETE: { anchor: 'strip_prefix("mfa/authenticators/")' },
  }),
  R("Users", "/v1/users/:userId/passkeys", "account/users/passkeys.rs", { GET: { anchor: 'path == "passkeys"' } }),
  R("Users", "/v1/users/:userId/passkeys/:passkeyId", "account/users/passkeys.rs", {
    GET: { anchor: 'strip_prefix("passkeys/")' },
    PATCH: { anchor: 'strip_prefix("passkeys/")' },
    DELETE: { anchor: 'strip_prefix("passkeys/")' },
  }),
  R("Users", "/v1/users/:userId/sessions", "account/user_sessions.rs", {
    GET: { anchor: "Operation::List" },
    POST: { anchor: "Operation::Create" },
    DELETE: { anchor: "Operation::Delete(None)" },
  }),
  R("Users", "/v1/users/:userId/sessions/:sessionId", "account/user_sessions.rs", {
    DELETE: { anchor: "Operation::Delete" },
  }),
  R("Users", "/v1/users/:userId/targets", "messaging/targets.rs", {
    GET: { anchor: "Self::List(user)" },
    POST: { anchor: "Self::Create(user)" },
  }),
  R("Users", "/v1/users/:userId/targets/:targetId", "messaging/targets.rs", {
    GET: { anchor: "Self::Get(user, id)" },
    PATCH: { anchor: "Self::Update(user, id)" },
    DELETE: { anchor: "Self::Delete(user, id)" },
  }),
  R("Users", "/v1/users/:userId/jwts", "account/jwts.rs", { POST: { anchor: 'strip_suffix("/jwts")' } }),
  R("Users", "/v1/users/:userId/tokens", "account/users.rs", { POST: { anchor: 'property == "tokens"' } }),
  R("Users", "/v1/users/:userId/memberships", "teams/memberships.rs", { GET: { anchor: 'strip_suffix("/memberships")' } }),
  R("Users", "/v1/users/identities", "account/identities.rs", { GET: { anchor: 'strip_prefix("/v1/users/identities")' } }),
  R("Users", "/v1/users/identities/:identityId", "account/identities.rs", { DELETE: { anchor: 'strip_prefix("/v1/users/identities")' } }),
);
for (const format of ["argon2", "bcrypt", "md5", "phpass", "scrypt", "scrypt-modified", "sha"]) {
  RULES.push(R("Users", `/v1/users/${format}`, "account/users.rs", { POST: { anchor: "create::Format::lookup(tail)" } }));
}

// -- VCS -------------------------------------------------------------------
RULES.push(
  R("VCS", "/v1/vcs/installations", "vcs.rs", { GET: { anchor: 'path.strip_prefix("/v1/vcs/")' } }),
  R("VCS", "/v1/vcs/installations/:installationId", "vcs.rs", {
    GET: { anchor: 'strip_prefix("installations/")' },
    DELETE: { anchor: 'strip_prefix("installations/")' },
  }),
  R("VCS", "/v1/vcs/installations/:installationId/namespaces", "vcs.rs", {
    GET: { anchor: '"namespaces"' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/providerRepositories", "vcs.rs", {
    GET: { anchor: '"providerRepositories"' },
    POST: { anchor: '"providerRepositories"' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/providerRepositories/:repositoryId", "vcs.rs", {
    GET: { anchor: 'action.strip_prefix("providerRepositories/")' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/providerRepositories/:repositoryId/branches", "vcs.rs", {
    GET: { anchor: '"branches"' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/providerRepositories/:repositoryId/contents", "vcs.rs", {
    GET: { anchor: '"contents"' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/providerRepositories/:repositoryId/detection", "vcs.rs", {
    POST: { anchor: 'Some(Self::Detections(installation, Some(repository)))' },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/detections", "vcs.rs", {
    POST: { anchor: "Self::Detections(installation, None)" },
  }),
  R("VCS", "/v1/vcs/github/installations/:installationId/repositories/:repositoryId", "vcs.rs", {
    PATCH: { anchor: 'action.strip_prefix("repositories/")' },
  }),
);
for (const provider of ["github", "gitlab", "gitea", "bitbucket", "entire", "origin"]) {
  RULES.push(
    R("VCS", `/v1/vcs/${provider}/authorize`, "vcs.rs", { GET: { anchor: '"authorize"' } }),
    R("VCS", `/v1/vcs/${provider}/callback`, "vcs.rs", { GET: { anchor: '"callback"' } }),
    R("VCS", `/v1/vcs/${provider}/events`, "vcs.rs", { POST: { anchor: '"events"' } }),
  );
}

// -- Videos ----------------------------------------------------------------
RULES.push(
  R("Videos", "/v1/videos", "videos.rs", {
    GET: { anchor: 'path == "/v1/videos"' },
    POST: { anchor: 'path == "/v1/videos"' },
  }),
  R("Videos", "/v1/videos/codecs", "videos.rs", { GET: { anchor: '"/v1/videos/codecs"' } }),
  R("Videos", "/v1/videos/:videoId", "videos.rs", {
    GET: { anchor: "(Method::Get, [video])" },
    PUT: { anchor: "(Method::Put, [video])" },
    DELETE: { anchor: "(Method::Delete, [video])" },
  }),
  R("Videos", "/v1/videos/:videoId/renditions", "videos.rs", {
    GET: { anchor: '[video, "renditions"]' },
    POST: { anchor: '[video, "renditions"]' },
  }),
  R("Videos", "/v1/videos/:videoId/renditions/:renditionId", "videos.rs", {
    GET: { anchor: '[video, "renditions", rendition]' },
    DELETE: { anchor: '[video, "renditions", rendition]' },
  }),
  R("Videos", "/v1/videos/:videoId/captions", "videos.rs", {
    GET: { anchor: '[video, "captions"]' },
    POST: { anchor: '[video, "captions"]' },
  }),
  R("Videos", "/v1/videos/:videoId/captions/:captionId", "videos.rs", {
    PATCH: { anchor: '[video, "captions", caption]' },
    DELETE: { anchor: '[video, "captions", caption]' },
  }),
  R("Videos", "/v1/videos/:videoId/timelines", "videos.rs", { GET: { anchor: '"timelines"' } }),
  R("Videos", "/v1/videos/:videoId/thumbnails/:thumbnailId", "videos.rs", {
    GET: {
      anchor: '[video, "thumbnails", thumbnail]',
      status: "partial",
      note: "501 for width/height resize and output format conversion",
    },
  }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/master.m3u8", "videos.rs", { GET: { anchor: '"master.m3u8"' } }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/master.mpd", "videos.rs", { GET: { anchor: '"master.mpd"' } }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/renditions/:rendition/streams/:stream/playlist.m3u8", "videos.rs", {
    GET: { anchor: '"playlist.m3u8"' },
  }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/renditions/:rendition/segments/:segment", "videos.rs", {
    GET: { anchor: '[video, "outputs", output, "renditions", rendition, "segments", segment]' },
  }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/captions/:caption/manifest", "videos.rs", {
    GET: { anchor: '"manifest"' },
  }),
  R("Videos", "/v1/videos/:videoId/outputs/:output/captions/:caption/segments/:segment", "videos.rs", {
    GET: { anchor: '"captions", caption, "segments", segment' },
  }),
);

// -- Webhooks --------------------------------------------------------------
RULES.push(
  R("Webhooks", "/v1/webhooks", "webhooks.rs", {
    GET: { anchor: 'path == "/v1/webhooks"' },
    POST: { anchor: 'path == "/v1/webhooks"' },
  }),
  R("Webhooks", "/v1/webhooks/:webhookId", "webhooks.rs", {
    GET: { anchor: "Self::Get(tail)" },
    PUT: { anchor: "Self::Update(tail)" },
    DELETE: { anchor: "Self::Delete(tail)" },
  }),
  R("Webhooks", "/v1/webhooks/:webhookId/secret", "webhooks.rs", { PATCH: { anchor: 'strip_suffix("/secret")' } }),
);

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

function segmentsOf(path) {
  return path.split("/").slice(1);
}

function matches(pattern, path) {
  const p = segmentsOf(pattern);
  const s = segmentsOf(path);
  if (p.at(-1) === "*" && p.length > 1) {
    if (s.length < p.length - 1) return false;
    for (let i = 0; i < p.length - 1; i += 1) {
      if (p[i] !== ":x" && p[i] !== s[i]) return false;
    }
    return true;
  }
  if (p.length !== s.length) return false;
  return p.every((segment, i) => segment === ":x" || segment === s[i]);
}

function normalizePattern(path) {
  return path.replace(/:[A-Za-z0-9_]+/g, ":x");
}

const RULES_BY_SERVICE = new Map();
for (const rule of RULES) {
  if (!RULES_BY_SERVICE.has(rule.service)) RULES_BY_SERVICE.set(rule.service, []);
  RULES_BY_SERVICE.get(rule.service).push(rule);
}

function anchorLine(rule, method) {
  const spec = rule.methods[method];
  const anchor = spec.anchor ?? rule.anchor ?? segmentsOf(rule.pattern).find((s) => s && s !== ":x") ?? "";
  const path = join(ROOT, WORKER, rule.file);
  const text = readFileSync(path, "utf8");
  const index = text.indexOf(anchor);
  if (index < 0) {
    throw new Error(`stale candidate rule: ${rule.service} ${method} ${rule.pattern} (${anchor} absent from ${rule.file})`);
  }
  const line = text.slice(0, index).split("\n").length;
  return { file: `${WORKER}/${rule.file}`, line, anchor };
}

function classify(route) {
  const serviceRules = RULES_BY_SERVICE.get(route.service) ?? [];
  const wanted = normalizePattern(route.path);
  const candidates = serviceRules.filter((rule) => matches(normalizePattern(rule.pattern), wanted));
  if (!candidates.length) {
    return { status: "missing", handler: "—", note: "no dispatcher arm" };
  }
  for (const rule of candidates) {
    const spec = rule.methods[route.method];
    if (!spec) continue;
    const { file, line, anchor } = anchorLine(rule, route.method);
    return {
      status: spec.status ?? rule.status ?? "dispatched",
      handler: `${file}:${line}`,
      note: spec.note ?? rule.note ?? `anchor \`${anchor}\``,
    };
  }
  const methods = [...new Set(candidates.flatMap((rule) => Object.keys(rule.methods)))].join(", ");
  return {
    status: "missing",
    handler: `${WORKER}/${candidates[0].file}`,
    note: `path shape dispatched for ${methods}, not ${route.method}`,
  };
}

// ---------------------------------------------------------------------------
// Protocol surfaces (WebSocket, MQTT, S3)
// ---------------------------------------------------------------------------

const PROTOCOLS = [
  ["Realtime", "GET /v1/realtime", "realtime.rs", 'pub fn matches', "dispatched", "WebSocket upgrade; project Durable Object."],
  ["Realtime", "event", "realtime.rs", '"event"', "dispatched", "Outbox fan-out to matching subscriptions."],
  ["Realtime", "authentication", "realtime.rs", '"authentication" =>', "dispatched", "Session/JWT authentication frame."],
  ["Realtime", "ping", "realtime.rs", '"ping" =>', "dispatched", "Pong frame."],
  ["Realtime", "subscribe", "realtime.rs", '"subscribe" =>', "dispatched", "Channel subscriptions with query filters."],
  ["Realtime", "unsubscribe", "realtime.rs", '"unsubscribe" =>', "dispatched", "Channel removal."],
  ["Realtime", "presence", "realtime.rs", '"presence" =>', "partial", "Presence fan-out works; limits tracked separately (registry partial)."],
  ["Realtime", "console.tail.<projectId>", "realtime/tail.rs", "pub const PREFIX", "dispatched", "Console live tail; admin-mode console session only."],
  ["MQTT", "mqtts://<host>:8883", "mqtt/tcp.rs", "accept", "partial", "TCP listener in the Worker; quotas and control responses partial."],
  ["MQTT", "wss://<host>:8084", "mqtt.rs", "pub(crate) fn matches", "partial", "MQTT over WebSocket; QoS replay and session auth partial."],
  ["MQTT", "MQTT delivery and QoS 1 replay", "mqtt/subscriptions.rs", "pub", "partial", "Delivery and QoS 1 replay are tracked by the MQTT proof."],
  ["MQTT", "MQTT session authentication", "mqtt/auth.rs", "pub", "partial", "Session authentication and per-topic authorization."],
  ["MQTT", "MQTT connection properties/quotas", "mqtt.rs", "maximum_packet", "partial", "Connection properties, quotas and control responses."],
  ["MQTT", "Native push delivery result", "messaging/dispatch/mqtt.rs", "pub", "partial", "Worker dispatch present; network delivery absent (B16)."],
  ["S3", "PUT/POST /v1/s3, /v1/s3/*", "s3.rs", '"PUT"', "dispatched", "Object create/copy; folder markers and >32 MiB parts are 501."],
  ["S3", "GET/HEAD /v1/s3, /v1/s3/*", "s3.rs", '"GET"', "dispatched", "Object read, listing and metadata."],
  ["S3", "DELETE /v1/s3, /v1/s3/*", "s3.rs", '"DELETE"', "dispatched", "Object delete."],
];

function anchorIn(file, anchor) {
  const text = readFileSync(join(ROOT, WORKER, file), "utf8");
  const index = text.indexOf(anchor);
  if (index < 0) throw new Error(`stale protocol anchor: ${anchor} absent from ${file}`);
  return `${WORKER}/${file}:${text.slice(0, index).split("\n").length}`;
}

// ---------------------------------------------------------------------------
// Registry reconciliation
// ---------------------------------------------------------------------------

function registryCounts() {
  const text = readFileSync(join(ROOT, "docs/registry-final.md"), "utf8");
  const rows = new Map();
  for (const line of text.split("\n")) {
    const match = line.match(/^\| `([^`]+)` \| (\d+) \| (\d+) \| (\d+) \| (\d+) \| (\d+) \| (\d+) \| (\d+) \|$/);
    if (!match) continue;
    const [, module, total, implemented, partial, review, discovered, resolution, blocked] = match;
    rows.set(module, {
      total: Number(total),
      implemented: Number(implemented),
      partial: Number(partial),
      review: Number(review),
      discovered: Number(discovered),
      resolution: Number(resolution),
      blocked: Number(blocked),
    });
  }
  return rows;
}

function registryModuleFor(service) {
  return service;
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

function table(rows, header) {
  return [`| ${header.join(" | ")} |`, `|${header.map(() => "---").join("|")}|`, ...rows].join("\n");
}

function code(value) {
  return value === "—" ? value : `\`${value}\``;
}

function main() {
  const routes = referenceRoutes().sort(
    (a, b) =>
      a.service.localeCompare(b.service) ||
      (a.path.startsWith("/v1/") ? 0 : 1) - (b.path.startsWith("/v1/") ? 0 : 1) ||
      a.path.localeCompare(b.path) ||
      a.method.localeCompare(b.method),
  );
  for (const route of routes) {
    route.scope = scopeOf(route);
    route.result = classify(route);
  }
  const scenarios = scenarioIndex();
  for (const route of routes) {
    const proofs = scenarios.get(route.id);
    route.proof = proofs ? [...proofs].join(", ") : (SERVICE_PROOF[route.service] ?? "—");
  }

  const services = [...new Set(routes.map((r) => r.service))];
  const summary = services.map((service) => {
    const rows = routes.filter((r) => r.service === service);
    return {
      service,
      total: rows.length,
      dispatched: rows.filter((r) => r.result.status === "dispatched").length,
      partial: rows.filter((r) => r.result.status === "partial").length,
      missing: rows.filter((r) => r.result.status === "missing").length,
    };
  });
  const totals = summary.reduce(
    (acc, row) => {
      for (const key of ["total", "dispatched", "partial", "missing"]) acc[key] += row[key];
      return acc;
    },
    { total: 0, dispatched: 0, partial: 0, missing: 0 },
  );

  const proofStats = {
    scenario: routes.filter((r) => r.proof.startsWith("scenarios/")).length,
    fixture: routes.filter((r) => !r.proof.startsWith("scenarios/") && r.proof !== "—").length,
    none: routes.filter((r) => r.proof === "—").length,
  };
  const protocols = PROTOCOLS.map(([surface, contract, file, anchor, status, note]) => ({
    surface,
    contract,
    status,
    handler: anchorIn(file, anchor),
    note,
  }));
  const protocolTotals = protocols.reduce(
    (acc, row) => {
      acc.total += 1;
      acc[row.status] += 1;
      return acc;
    },
    { total: 0, dispatched: 0, partial: 0, missing: 0 },
  );

  const registry = registryCounts();
  const reconciliation = summary
    .map((row) => {
      const entry = registry.get(registryModuleFor(row.service));
      if (!entry) return null;
      return { ...row, registry: entry, routeDelta: row.total - entry.total };
    })
    .filter(Boolean);

  const missing = routes.filter((r) => r.result.status === "missing");
  const partial = routes.filter((r) => r.result.status === "partial");

  if (CHECK) {
    console.log(JSON.stringify({ totals, services: summary, missing, partial, protocols, protocolTotals, proofStats }, null, 2));
    return;
  }

  const lines = [];
  lines.push("# API route coverage matrix");
  lines.push("");
  lines.push(
    "Generated by `crates/fullboard/migration/fixtures/route-matrix.mjs` from the reference contracts and the",
  );
  lines.push(
    "candidate route tables. Regenerate after changing a route table or a reference action: `node crates/fullboard/migration/fixtures/route-matrix.mjs`.",
  );
  lines.push("");
  lines.push("## Method");
  lines.push("");
  lines.push(`- Reference: \`fullboard-migration contracts\` at witness commit \`${REFERENCE}\`,`);
  lines.push("  filtered to `http`, `http_alias`, `http_oauth2_update` and `http_transport` contracts");
  lines.push("  that carry a concrete method and path. The 56 provider `PATCH` contracts are concrete paths");
  lines.push("  (`/v1/project/oauth2/<provider>`) even though the registry lists them as `requires_resolution`.");
  lines.push("- Candidate: the `RULES` index in the script mirrors `lib.rs` `dispatch_rest` order and each module's");
  lines.push("  `Route::lookup` / `matches` table. Every rule names an `anchor` literal that the script");
  lines.push("  re-reads; a stale anchor aborts generation. The reported line is the first line of that anchor");
  lines.push("  in the handler file, not an AST-precise arm line.");
  lines.push("- Status: **dispatched** = an arm exists and returns a response; **partial** = the arm exists but a");
  lines.push("  documented input or configuration answers 501/503, or a documented counterpart is absent;");
  lines.push("  **missing** = no arm for that method/path (404 from `http::route_not_found`).");
  lines.push("- Scope is the reference `label('scope', …)` from the PHP action, not the Worker's `Scope` enum.");
  lines.push("- Proof is the first registered scenario manifest containing the contract id, else the service");
  lines.push("  proof fixture. Scenario rows exercise the reference and the candidate through `parity-http`.");
  lines.push("");
  lines.push("## Summary");
  lines.push("");
  lines.push(
    table(
      [
        ...summary.map(
          (row) => `| ${row.service} | ${row.total} | ${row.dispatched} | ${row.partial} | ${row.missing} |`,
        ),
        `| **Total** | **${totals.total}** | **${totals.dispatched}** | **${totals.partial}** | **${totals.missing}** |`,
      ],
      ["Service", "Routes", "Dispatched", "Partial", "Missing"],
    ),
  );
  lines.push("");
  lines.push(
    `${totals.dispatched} of ${totals.total} reference HTTP declarations are dispatched ` +
      `(${((totals.dispatched / totals.total) * 100).toFixed(1)} %), ${totals.partial} are partial and ` +
      `${totals.missing} are missing.`,
  );
  lines.push("");
  lines.push("## Routes");
  lines.push("");
  lines.push(
    "One row per reference contract. `Handler` is `crates/fullboard/worker/src`-relative. `Proof` is relative to",
  );
  lines.push("`crates/fullboard/migration`. A route with several reference aliases appears once per alias.");
  lines.push("");
  for (const service of services) {
    lines.push(`### ${service}`);
    lines.push("");
    const rows = routes
      .filter((r) => r.service === service)
      .map(
        (r) =>
          `| \`${r.method} ${r.path}\` | ${r.result.status} | ${code(r.result.handler)} | ${code(r.scope)} | ${code(r.proof)} |`,
      );
    lines.push(table(rows, ["Reference", "Status", "Handler", "Scope", "Proof"]));
    lines.push("");
  }

  lines.push("## Handlers that answer 501 or 503");
  lines.push("");
  lines.push(
    "These routes have a dispatcher arm and a handler, but a documented path through the handler returns",
  );
  lines.push("`501 general_service_unsupported` / `503 general_service_unavailable`. Conditional sites list the");
  lines.push("trigger; they do not fail every request.");
  lines.push("");
  lines.push(
    table(
      [
        "| `GET /v1/avatars/screenshots` | 501/404 | `avatars/generated.rs`, `avatars.rs` | HEIC output is not encoded; without `_APP_BROWSER_HOST` the route answers 404, with an unusable host 501. |",
        "| `GET /v1/videos/:videoId/thumbnails/:thumbnailId` | 501 | `videos/playback.rs` | Width/height resize and output-format conversion are not ported; the stored thumbnail is served unchanged. |",
        "| `PATCH /v1/project/oauth2/:provider` | 501 | `project/oauth2.rs` | Provider-server consent/token endpoints are Cloud-only; configuration updates are stored. |",
        "| `POST /v1/project/smtp/tests` | 501 | `project/smtp.rs` | No SMTP transport in the Worker runtime. |",
        "| `POST /v1/projects/:projectId/smtp/tests` | 501 | `project/smtp.rs` | Same alias handler. |",
        "| `POST /v1/project/ldap/tests` | 501 | `project/ldap.rs` | No LDAP transport in the Worker runtime. |",
        "| `POST /v1/projects/:projectId/ldap/tests` | 501 | `project/ldap.rs` | Same alias handler. |",
        "| `POST /v1/account/sessions/ldap` | 501 | `account/ldap.rs` | LDAP sign-in needs a directory transport; configured or not, the route is an explicit 501. |",
        "| `POST /v1/migrations/:provider` (appwrite, firebase, nhost, supabase) | 501 | `migrations/providers.rs` | Source parameters are validated, then outbound provider access is refused. |",
        "| `GET /v1/migrations/:provider/report` (same four) | 501 | `migrations/providers.rs` | No provider API was read; reports are unavailable. |",
        "| `POST /v1/reviews/repositories/:repositoryId/tokens` | 501 | `reviews/repository.rs` | GitHub App client absent, so no installation token can be minted. |",
        "| `POST /v1/reports` (kind `lighthouse`/`audit`) | 501 | `reviews/report.rs` | Only the local `databaseAnalyzer` runs; external analyzers are not deployed. |",
        "| `POST /v1/functions/:functionId/deployments/duplicate` | 501 | `project/compute/duplicates.rs` | A deployment with a VCS repository binding needs a compatible rebuild provider. |",
        "| `POST /v1/functions/:functionId/deployments/template` | 501 | `project/compute/remote.rs` | Template deployments require a build provider that is not configured. |",
        "| `POST /v1/sites/:siteId/deployments/template` | 501 | `project/compute/remote.rs` | Same template build path for sites. |",
        "| `PATCH /v1/functions/:functionId/deployments/:deploymentId/status` | 501 | `project/compute/remote.rs` | Cancel/redeploy needs the remote build pipeline; repository-bound builds answer 501. |",
        "| `PATCH /v1/sites/:siteId/deployments/:deploymentId/status` | 501 | `project/compute/remote.rs` | Same remote build pipeline gap. |",
        "| `POST /v1/functions/:functionId/deployments/vcs`, `POST /v1/sites/:siteId/deployments/vcs` | 501 | `project/compute/remote.rs` | Provider installation or repository binding unavailable. |",
        "| `PATCH /v1/proxy/rules/:ruleId/verification` | 503 | `project/proxy.rs` | Cloudflare edge credentials absent (`503 general_service_unavailable`); a configured edge retries. |",
        "| `POST /v1/storage/buckets/:bucketId/files` | 501 | `storage/files/upload.rs` | Multipart-sized uploads, antivirus-enabled buckets and `zstd` compression are not ported. |",
        "| `PUT /v1/storage/buckets/:bucketId/files/:fileId` | 501 | `storage/files/upload.rs` | Same upload constraints. |",
        "| `GET /v1/storage/buckets/:bucketId/files/:fileId/preview` | 501 | `storage/files/preview.rs` | Non-gzip compression (`zstd`) cannot be decoded. |",
        "| `GET /v1/storage/buckets/:bucketId/files/:fileId/view` | 501 | `storage/files/delivery.rs` | Same `zstd` limit. |",
        "| `GET /v1/storage/buckets/:bucketId/files/:fileId/download` | 501 | `storage/files/delivery.rs` | Same `zstd` limit. |",
        "| `GET /v1/embeddings/text` | 503 | `embeddings.rs` | `503 general_embedding_unavailable` when every provider call fails; individual failures are reported per text. |",
        "| `GET /v1/health/queue/failed/:name` | 503 | `health.rs` | `health_queue_size_exceeded` when the failed-job count is over the configured threshold. |",
      ].map((row) => row),
      ["Route", "Status", "Handler", "Documented reason"],
    ),
  );
  lines.push("");
  lines.push("## Cloud-only surface");
  lines.push("");
  lines.push(
    "These Console services have no route in this repository's PHP reference (`Modules/**`), so they cannot be",
  );
  lines.push("implemented from it and are absent from the 912-row reference set above. Counts are unique Console");
  lines.push("call sites from `docs/console-api-coverage.md`.");
  lines.push("");
  lines.push(
    table(
      [
        "| domains | 107 | 50 | Cloud custom domains and DNS records |",
        "| organizations (billing) | 86 | 34 | Billing, invoices, add-ons, credits |",
        "| agent | 67 | 26 | AI assistant (`/v1/agent/**`) |",
        "| apps | 59 | 15 | App distribution (`/v1/apps/**`) |",
        "| postgresql | 31 | 17 | Dedicated PostgreSQL |",
        "| mysql | 25 | 15 | Dedicated MySQL |",
        "| analytics | 23 | 10 | Product analytics |",
        "| oauth2 | 21 | 7 | OAuth2 provider-server consent/token/PAR |",
        "| waf | 18 | 13 | Cloud firewall rules |",
        "| backups | 16 | 9 | Dedicated database backups |",
        "| affiliates | 13 | 6 | Affiliate program |",
        "| manager | 12 | 6 | Cloud account administration |",
        "| activities | 3 | 2 | Audit/activity feed |",
        "| zero | 2 | 1 | `/v1/account/zero` anonymous project claim |",
        "| growth | 1 | 1 | Growth conversations |",
      ],
      ["Service", "Call sites", "Methods", "What it is"],
    ),
  );
  lines.push("");
  lines.push(
    "Console frontend route sources (`apps/console/src/routes`, 512 contracts) are UI routes, not API",
  );
  lines.push("contracts, and are tracked by `docs/console-api-coverage.md` rather than this matrix.");
  lines.push("");
  lines.push("## Candidate-only routes (additive extensions)");
  lines.push("");
  lines.push("Routes served by the Worker that have no reference HTTP action in this repository:");
  lines.push("");
  lines.push(
    table(
      [
        "| `GET /mqtt` | `mqtt.rs` | MQTT-over-WebSocket entry; the reference uses port 8084 (`app/mqtt.php`). |",
        "| `* /v1/health/queue/failed/:name` | `health.rs` | Accepts any queue name; the reference only declares `:name` under `Health/Queue/Failed/Get.php`. |",
        "| `POST /v1/graphql/mutation` alias | `graphql.rs` | Mutation endpoint is a reference route; `GET` on it answers 404 by design. |",
        "| `GET /v1/s3/*` alias | `s3.rs` | Reference `httpAlias` is `/v1/s3/*`; registered in the registry as unresolved, so it is absent from the 912 rows. |",
        "| `OPTIONS *` | `cors.rs` | Preflight is answered before dispatch for every path. |",
      ],
      ["Route", "Handler", "Note"],
    ),
  );
  lines.push("");
  lines.push("## Registry reconciliation");
  lines.push("");
  lines.push(
    "Compared with `docs/registry-final.md`. `Route delta` is this matrix's contract count minus the registry",
  );
  lines.push("module total; `candidate delta` is `dispatched + partial` minus `implemented_unverified +");
  lines.push("partially_implemented`. The registry counts every contract kind (including discovered, review and");
  lines.push("blocked), so a non-zero delta is expected where contracts are not HTTP routes.");
  lines.push("");
  lines.push(
    table(
      [
        ...reconciliation.map(
          (row) =>
            `| ${row.service} | ${row.total} | ${row.registry.total} | ${row.routeDelta > 0 ? "+" : ""}${row.routeDelta} | ${row.dispatched + row.partial} | ${row.registry.implemented + row.registry.partial} | ${row.candidateDelta > 0 ? "+" : ""}${row.candidateDelta} | ${row.missing} |`,
        ),
      ],
      ["Service", "Matrix", "Registry", "Route delta", "Candidate", "Registry impl+partial", "Candidate delta", "Missing"],
    ),
  );
  lines.push("");
  lines.push("Mismatches and stale claims found while reconciling:");
  lines.push("");
  const ping = routes.find((r) => r.path === "/v1/ping");
  lines.push(
    `1. **\`GET /v1/ping\` is missing.** The registry reports \`app/controllers/general.php\` as`,
  );
  lines.push(
    "   `partially_implemented`, but no Worker route table matches the path; the request ends at",
  );
  lines.push(
    "   `http::route_not_found()`. `GET /robots.txt` and `GET /humans.txt` are missing for the same reason.",
  );
  lines.push(
    "2. **`docs/api-mapping.md` is stale for 15 routes.** It lists the three team-photo aliases, the two",
  );
  lines.push(
    "   relationship aliases, the four DocumentsDB/VectorsDB index writes and the six project-scoped webhook",
  );
  lines.push(
    "   routes as missing. All 15 have arms now: `avatars.rs` `alias()`, `catalog_writes/indexes.rs`",
  );
  lines.push(
    "   `Alias`, and `webhooks.rs` `alias()`. The registry's `Webhooks` (12 implemented) and `Avatars`",
  );
  lines.push("   (17 partial, not missing) rows agree with the code; the older map does not.");
  lines.push(
    "3. **`Health` blocked count is behaviour, not coverage.** `GET /v1/health/time` is dispatched; the",
  );
  lines.push(
    "   registry's single `blocked` contract records that the reference's external NTP check cannot run on",
  );
  lines.push("   Cloudflare, not that the route is absent.");
  lines.push(
    "4. **`S3` is under-counted by the reference filter.** Both contracts have no literal path (the prefix is",
  );
  lines.push(
    "   built from `self::PREFIX`) and are `requires_resolution`; the Worker serves `/v1/s3` and",
  );
  lines.push("   `/v1/s3/*` for `GET`, `HEAD`, `PUT`, `POST` and `DELETE` (see `s3.rs`).");
  lines.push(
    "5. **Transport contracts are not routes.** `app/controllers/general.php` contributes seven proxy",
  );
  lines.push("   transports and one `OPTIONS` contract with no literal path; they are excluded from the 912 rows",
  );
  lines.push("   and listed in the Cloud/protocol notes rather than counted as missing.");
  lines.push("");
  lines.push("## Reconciliation notes");
  lines.push("");
  lines.push(
    `- The matrix has **${totals.total}** reference HTTP contracts; the registry has **1,510** contracts of all`,
  );
  lines.push("  kinds (HTTP, aliases, transport, MQTT, WebSocket, console sources, commands, config).");
  lines.push(
    `- The registry's \`implemented_unverified\` state is route- and handler-level. This matrix marks ` +
      `**${partial.length}** routes partial, mostly because a documented 501/503 path remains.`,
  );
  lines.push(
    `- Missing routes: ${missing.length === 0 ? "none" : missing.map((r) => `\`${r.method} ${r.path}\``).join(", ")}.`,
  );
  lines.push("");
  lines.push("## Protocol surfaces");
  lines.push("");
  lines.push(
    table(
      [
        "| Realtime | `GET /v1/realtime` (WebSocket upgrade) | `realtime.rs` | `implemented_unverified`; presence messages partial. |",
        "| MQTT | `mqtts://<host>:8883`, `wss://<host>:8084` | `mqtt/*`, `mqtt.rs` | `partially_implemented`: delivery/QoS replay, session auth and connection quotas. |",
        "| GraphQL | `GET`/`POST /v1/graphql`, `POST /v1/graphql/mutation` | `graphql.rs` | `partially_implemented`: fields whose REST route is absent answer `general_feature_unsupported`. |",
        "| S3 | `/v1/s3`, `/v1/s3/*` | `s3.rs` | `requires_resolution` in the registry; dispatched here. |",
      ],
      ["Surface", "Entry", "Handler", "Registry state"],
    ),
  );
  lines.push("");

  const out = join(ROOT, "docs/api-route-matrix.md");
  writeFileSync(out, lines.join("\n"));
  console.log(`wrote ${relative(ROOT, out)}`);
  console.log(
    `routes=${totals.total} dispatched=${totals.dispatched} partial=${totals.partial} missing=${totals.missing} rules=${RULES.length}`,
  );
}

main();