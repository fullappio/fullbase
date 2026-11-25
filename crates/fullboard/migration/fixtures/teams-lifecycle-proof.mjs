// Teams lifecycle, role matrix, privacy and last-owner concurrency proof.
//
// Exercises the 13 Teams contracts plus their audit/outbox side effects on a
// real Worker bundle: team CRUD, preferences, membership CRUD, invitation
// create/resend/accept, privacy filtering, console-only owner protection and
// concurrent owner removals.
//
// Run after building the Worker and applying the migrations in a fresh local
// state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-teams-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-teams-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/teams-lifecycle-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-teams-state/v3
//
// The proof seeds five isolated projects (A, B, private, no-invites, console),
// their keys, users, sessions, teams and memberships directly in D1, then
// drives the HTTP routes. Abuse limits are disabled so the scenario count is
// deterministic; the invitation secret is a seeded SHA-256 digest, matching an
// imported invitation.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node teams-lifecycle-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const A = "teams-proof-a";
const B = "teams-proof-b";
const PRIVATE = "teams-proof-private";
const NOINVITES = "teams-proof-noinvites";
const CONSOLE = "console";
const KEY_A = "standard_teams_proof_a";
const KEY_A_READ = "standard_teams_proof_a_read";
const KEY_A_WRITE = "standard_teams_proof_a_write";
const KEY_A_USERS = "standard_teams_proof_a_users";
const KEY_B = "standard_teams_proof_b";
const KEY_PRIVATE = "standard_teams_proof_private";
const KEY_NOINVITES = "standard_teams_proof_noinvites";
const KEY_CONSOLE = "standard_teams_proof_console";
const PENDING_SECRET = "proof-invitation-secret";
const WRONG_SECRET = "proof-wrong-secret";
const BOTH_SECRET = "proof-both-secret";
const PHONE_SECRET = "proof-phone-secret";
const MOVED_SECRET = "proof-moved-secret";
const STAMP = "2026-01-01T00:00:00.000+00:00";

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "teams-lifecycle-proof:" + scenario, status: "passed" });

const sha256 = (value) => createHash("sha256").update(value).digest("hex");
const credential = (user, secret) => Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");

const policy = (privacy, invites = true) =>
  JSON.stringify({
    invites,
    duration: 3600,
    limit: 0,
    emailPassword: true,
    membershipsUserName: privacy,
    membershipsUserEmail: privacy,
    membershipsMfa: privacy,
    membershipsUserId: privacy,
    membershipsUserPhone: privacy,
    membershipsUserAccessedAt: privacy,
    disposableEmails: false,
    canonicalEmails: false,
    freeEmails: false,
    corporateEmails: false,
  });

function profile(id, name, email, { phone = "", verified = false, mfa = false } = {}) {
  const targets = [];
  if (email) {
    targets.push({
      $id: "target-" + id,
      $createdAt: STAMP,
      $updatedAt: STAMP,
      name: "",
      userId: id,
      providerId: "",
      providerType: "email",
      identifier: email,
      expired: false,
    });
  }
  if (phone) {
    targets.push({
      $id: "target-sms-" + id,
      $createdAt: STAMP,
      $updatedAt: STAMP,
      name: "",
      userId: id,
      providerId: "",
      providerType: "sms",
      identifier: phone,
      expired: false,
    });
  }
  return JSON.stringify({
    $id: id,
    $createdAt: STAMP,
    $updatedAt: STAMP,
    name,
    registration: STAMP,
    status: true,
    labels: [],
    passwordUpdate: "",
    email,
    phone,
    emailVerification: verified,
    phoneVerification: false,
    mfa,
    prefs: {},
    targets,
    accessedAt: STAMP,
    impersonator: false,
  });
}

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
    queueProducers: { EVENTS: "teams-proof-events" },
    queueConsumers: { "teams-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      AUTH_EMAIL_FROM: "proof@proof.local",
      _APP_OPENSSL_KEY_V1: "synthetic-teams-proof-key",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

let db;

async function one(sql, ...args) {
  return db.prepare(sql).bind(...args).first();
}

async function all(sql, ...args) {
  return (await db.prepare(sql).bind(...args).all()).results;
}

async function send(method, path, { project = A, key, session, json, headers = {} } = {}) {
  const requestHeaders = { "x-appwrite-project": project, ...headers };
  if (key) {
    requestHeaders["x-appwrite-key"] = key;
  }
  if (session) {
    requestHeaders.cookie = `a_session_${project}=${session}`;
  }
  let body;
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: requestHeaders, body });
  const text = await response.text();
  return {
    status: response.status,
    body: text ? JSON.parse(text) : null,
    headers: response.headers,
  };
}

async function request(method, path, options = {}) {
  const expected = options.status ?? 200;
  const response = await send(method, path, options);
  const accepted = Array.isArray(expected) ? expected : [expected];
  if (!accepted.includes(response.status)) {
    throw new Error(
      `${method} ${path}: expected ${accepted.join("/")}, got ${response.status}: ${JSON.stringify(response.body)}`,
    );
  }
  return response;
}

function projectStatement(id, { privacy, invites = true, hosts = "proof.local" }) {
  return db
    .prepare(
      "INSERT INTO platform_projects (id, rest_enabled, account_enabled, services, auth_policy, platform_hosts) " +
        "VALUES (?1, 1, 1, ?2, ?3, ?4) ON CONFLICT(id) DO UPDATE SET services=excluded.services, " +
        "auth_policy=excluded.auth_policy, platform_hosts=excluded.platform_hosts",
    )
    .bind(
      id,
      JSON.stringify({ teams: true, users: true, account: true }),
      policy(privacy, invites),
      JSON.stringify([hosts]),
    );
}

function keyStatement(project, secret, scopes) {
  return db
    .prepare("INSERT INTO platform_project_keys (project_id, secret_digest, scopes) VALUES (?1, ?2, ?3)")
    .bind(project, sha256(secret), JSON.stringify(scopes));
}

function userStatement(project, id, name, email, options = {}) {
  return db
    .prepare(
      "INSERT INTO platform_users (project_id, id, enabled, password_reset_required, minimum_factors, prefs, " +
        "account_profile, email) VALUES (?1, ?2, 1, 0, 1, '{}', ?3, nullif(?4, ''))",
    )
    .bind(project, id, profile(id, name, email, options), email);
}

function sessionStatement(project, user, session, secret, factors = 1) {
  return db
    .prepare(
      "INSERT INTO platform_sessions (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors) " +
        "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(project, user, session, sha256(secret), Date.now() - 60_000, Date.now() + 3_600_000, factors);
}

function teamStatement(project, id, name) {
  return db
    .prepare(
      "INSERT INTO platform_teams (project_id, id, name, prefs, created_at, updated_at) VALUES (?1, ?2, ?3, '{}', ?4, ?4)",
    )
    .bind(project, id, name, STAMP);
}

function membershipStatement(project, id, team, user, roles, { confirmed = true, digest = null, joined = true } = {}) {
  return db
    .prepare(
      "INSERT INTO platform_memberships (project_id, id, team_id, user_id, roles, confirmed, created_at, updated_at, " +
        "invited_at, joined_at, invite_digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?7, ?8, ?9)",
    )
    .bind(
      project,
      id,
      team,
      user,
      JSON.stringify(roles),
      confirmed ? 1 : 0,
      STAMP,
      confirmed && joined ? STAMP : null,
      digest,
    );
}

async function seed() {
  const foundation = [
    projectStatement(A, { privacy: true }),
    projectStatement(B, { privacy: true }),
    projectStatement(PRIVATE, { privacy: false }),
    projectStatement(NOINVITES, { privacy: true, invites: false }),
    keyStatement(A, KEY_A, ["teams.read", "teams.write", "users.read", "users.write", "sessions.write", "account"]),
    keyStatement(A, KEY_A_READ, ["teams.read"]),
    keyStatement(A, KEY_A_WRITE, ["teams.write"]),
    keyStatement(A, KEY_A_USERS, ["users.read"]),
    keyStatement(B, KEY_B, ["teams.read", "teams.write"]),
    keyStatement(PRIVATE, KEY_PRIVATE, ["teams.read", "teams.write", "users.read"]),
    keyStatement(NOINVITES, KEY_NOINVITES, ["teams.read", "teams.write"]),
    keyStatement(CONSOLE, KEY_CONSOLE, ["teams.read", "teams.write", "users.read"]),

    userStatement(A, "proof-owner", "Proof Owner", "owner@proof.local", { verified: true }),
    userStatement(A, "proof-member", "Proof Member", "member@proof.local", { verified: true }),
    userStatement(A, "proof-invitee", "Proof Invitee", "invitee@proof.local"),
    userStatement(A, "proof-wrong-user", "Wrong Secret", "wrong@proof.local"),
    userStatement(A, "proof-voided-user", "Voided Invitee", "voided@proof.local"),
    userStatement(A, "proof-moved", "Moved Invitee", "moved-before@proof.local"),
    userStatement(A, "proof-both", "Both Addresses", "both@proof.local", { phone: "+15551234567" }),
    userStatement(A, "proof-phone-user", "Phone Invitee", "", { phone: "+15557654321" }),
    userStatement(A, "proof-outsider", "Proof Outsider", "outsider@proof.local"),
    userStatement(B, "proof-b-owner", "B Owner", "owner@b.proof.local", { verified: true }),
    userStatement(PRIVATE, "proof-private-owner", "Private Owner", "private-owner@proof.local", { verified: true }),
    userStatement(PRIVATE, "proof-private-member", "Private Member", "private-member@proof.local", { verified: true }),
    userStatement(NOINVITES, "proof-noinvite-owner", "No Invite Owner", "noinvite@proof.local", { verified: true }),
    userStatement(CONSOLE, "proof-console-owner", "Console Owner", "console-owner@proof.local", { verified: true }),
    userStatement(CONSOLE, "proof-console-other", "Console Developer", "console-other@proof.local", { verified: true }),
    userStatement(CONSOLE, "proof-console-pending", "Console Pending", "console-pending@proof.local"),
    userStatement(CONSOLE, "proof-console-outsider", "Console Outsider", "console-outsider@proof.local"),
    userStatement(CONSOLE, "proof-last-owner", "Last Owner", "last-owner@proof.local", { verified: true }),
    userStatement(CONSOLE, "proof-last-pending", "Last Pending", "last-pending@proof.local"),
    userStatement(CONSOLE, "proof-race-a", "Race A", "race-a@proof.local", { verified: true }),
    userStatement(CONSOLE, "proof-race-b", "Race B", "race-b@proof.local", { verified: true }),

    sessionStatement(A, "proof-owner", "session-owner", "proof-owner-session"),
    sessionStatement(A, "proof-member", "session-member", "proof-member-session"),
    sessionStatement(A, "proof-outsider", "session-outsider", "proof-outsider-session"),
    sessionStatement(A, "proof-both", "session-both", "proof-both-session"),
    sessionStatement(B, "proof-b-owner", "session-b-owner", "proof-b-owner-session"),
    sessionStatement(PRIVATE, "proof-private-owner", "session-private-owner", "proof-private-owner-session"),
    sessionStatement(NOINVITES, "proof-noinvite-owner", "session-noinvite", "proof-noinvite-session"),
    sessionStatement(CONSOLE, "proof-console-owner", "session-console-owner", "proof-console-owner-session"),
    sessionStatement(CONSOLE, "proof-console-other", "session-console-other", "proof-console-other-session"),
    sessionStatement(CONSOLE, "proof-console-outsider", "session-console-outsider", "proof-console-outsider-session"),
    sessionStatement(CONSOLE, "proof-last-owner", "session-last-owner", "proof-last-owner-session"),
    sessionStatement(CONSOLE, "proof-race-a", "session-race-a", "proof-race-a-session"),
    sessionStatement(CONSOLE, "proof-race-b", "session-race-b", "proof-race-b-session"),
  ];
  await db.batch(foundation);

  const graph = [
    teamStatement(A, "proof-team", "Proof Team A"),
    teamStatement(A, "proof-team-self", "Proof Team Self"),
    teamStatement(B, "proof-team-b", "Proof Team B"),
    teamStatement(PRIVATE, "proof-private-team", "Private Team"),
    teamStatement(NOINVITES, "proof-noinvite-team", "No Invite Team"),
    teamStatement(CONSOLE, "proof-org", "Proof Organization"),
    teamStatement(CONSOLE, "proof-org-last", "Last Owner Organization"),
    teamStatement(CONSOLE, "proof-race-1", "Race One"),
    teamStatement(CONSOLE, "proof-race-2", "Race Two"),
    teamStatement(CONSOLE, "proof-race-3", "Race Three"),
    teamStatement(CONSOLE, "proof-race-4", "Race Four"),

    membershipStatement(A, "proof-m-owner", "proof-team", "proof-owner", ["owner"]),
    membershipStatement(A, "proof-m-member", "proof-team", "proof-member", ["developer"]),
    membershipStatement(A, "proof-m-self-owner", "proof-team-self", "proof-owner", ["owner"]),
    membershipStatement(A, "proof-m-self-member", "proof-team-self", "proof-member", ["developer"]),
    membershipStatement(B, "proof-m-b-owner", "proof-team-b", "proof-b-owner", ["owner"]),
    membershipStatement(PRIVATE, "proof-m-private-owner", "proof-private-team", "proof-private-owner", ["owner"]),
    membershipStatement(PRIVATE, "proof-m-private-member", "proof-private-team", "proof-private-member", ["developer"]),
    membershipStatement(NOINVITES, "proof-m-noinvite-owner", "proof-noinvite-team", "proof-noinvite-owner", ["owner"]),
    membershipStatement(CONSOLE, "proof-m-console-owner", "proof-org", "proof-console-owner", ["owner"]),
    membershipStatement(CONSOLE, "proof-m-console-other", "proof-org", "proof-console-other", ["developer"]),
    membershipStatement(CONSOLE, "proof-m-console-pending", "proof-org", "proof-console-pending", ["owner"], {
      confirmed: false,
    }),
    membershipStatement(CONSOLE, "proof-m-last-owner", "proof-org-last", "proof-last-owner", ["owner"]),
    membershipStatement(CONSOLE, "proof-m-last-pending", "proof-org-last", "proof-last-pending", ["owner"], {
      confirmed: false,
    }),

    membershipStatement(A, "proof-pending", "proof-team", "proof-invitee", ["developer"], {
      confirmed: false,
      digest: sha256(PENDING_SECRET),
    }),
    membershipStatement(A, "proof-wrong", "proof-team", "proof-wrong-user", ["developer"], {
      confirmed: false,
      digest: sha256(WRONG_SECRET),
    }),
    membershipStatement(A, "proof-both", "proof-team", "proof-both", ["developer"], {
      confirmed: false,
      digest: sha256(BOTH_SECRET),
    }),
    membershipStatement(A, "proof-voided", "proof-team", "proof-voided-user", ["developer"], { confirmed: false }),
    membershipStatement(A, "proof-phone", "proof-team", "proof-phone-user", ["developer"], {
      confirmed: false,
      digest: sha256(PHONE_SECRET),
    }),
    membershipStatement(A, "proof-moved", "proof-team", "proof-moved", ["developer"], {
      confirmed: false,
      digest: sha256(MOVED_SECRET),
    }),

    membershipStatement(CONSOLE, "proof-race-1-a", "proof-race-1", "proof-race-a", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-1-b", "proof-race-1", "proof-race-b", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-2-a", "proof-race-2", "proof-race-a", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-2-b", "proof-race-2", "proof-race-b", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-3-a", "proof-race-3", "proof-race-a", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-3-b", "proof-race-3", "proof-race-b", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-4-a", "proof-race-4", "proof-race-a", ["owner"]),
    membershipStatement(CONSOLE, "proof-race-4-b", "proof-race-4", "proof-race-b", ["owner"]),
  ];

  await db.batch(graph);

  // The console project already exists from migration 0001. Its policy follows
  // app/config/console.php: every membership privacy flag is visible.
  await db
    .prepare(
      "UPDATE platform_projects SET services = ?1, auth_policy = ?2, platform_hosts = ?3 WHERE id = 'console'",
    )
    .bind(
      JSON.stringify({ teams: true, users: true, account: true }),
      policy(true),
      JSON.stringify(["localhost"]),
    )
    .run();
}

const OWNER_SESSION = credential("proof-owner", "proof-owner-session");
const MEMBER_SESSION = credential("proof-member", "proof-member-session");
const OUTSIDER_SESSION = credential("proof-outsider", "proof-outsider-session");

async function teamCount(project, id) {
  return one("SELECT count(*) AS total FROM platform_teams WHERE project_id = ?1 AND id = ?2", project, id);
}

async function membershipRow(project, id) {
  return one(
    "SELECT team_id, user_id, roles, confirmed, invite_digest FROM platform_memberships WHERE project_id = ?1 AND id = ?2",
    project,
    id,
  );
}

async function owners(project, team) {
  return all(
    "SELECT id FROM platform_memberships m WHERE m.project_id = ?1 AND m.team_id = ?2 AND m.confirmed = 1 " +
      "AND EXISTS (SELECT 1 FROM json_each(m.roles) r WHERE r.value = 'owner') ORDER BY m.id",
    project,
    team,
  );
}

async function outbox(project, filter = "") {
  return all(
    "SELECT actor_id, event, audit_event, audit_resource, payload, created_at FROM platform_outbox " +
      "WHERE project_id = ?1 " +
      filter +
      " ORDER BY id",
    project,
  );
}

function assertEvent(event, expected) {
  assert.equal(event.audit_event, expected.audit_event, "audit event");
  assert.equal(event.audit_resource, expected.audit_resource, "audit resource");
  assert.equal(event.actor_id, expected.actor_id ?? "", "audit actor");
  if (expected.event) {
    assert.equal(event.event, expected.event, "event name");
  }
}

async function run() {
  await seed();

  // ---------------------------------------------------------------------
  // 1. Team CRUD, preferences and project/team isolation.
  // ---------------------------------------------------------------------
  {
    const listA = await request("GET", "/teams", { key: KEY_A });
    assert.deepEqual(
      listA.body.teams.map((team) => team.$id).sort(),
      ["proof-team", "proof-team-self"],
      "project A lists only its own teams",
    );

    const listB = await request("GET", "/teams", { project: B, key: KEY_B });
    assert.deepEqual(listB.body.teams.map((team) => team.$id), ["proof-team-b"], "project B is isolated");

    const hidden = await request("GET", "/teams/proof-team", { project: B, key: KEY_B, status: 404 });
    assert.equal(hidden.body.type, "team_not_found", "cross-project team read is hidden");

    const hiddenWrite = await request("PUT", "/teams/proof-team", {
      project: B,
      key: KEY_B,
      json: { name: "Intruder" },
      status: 404,
    });
    assert.equal(hiddenWrite.body.type, "team_not_found", "cross-project write is hidden");

    const hiddenDelete = await request("DELETE", "/teams/proof-team", { project: B, key: KEY_B, status: 404 });
    assert.equal(hiddenDelete.body.type, "team_not_found", "cross-project delete is hidden");

    const outsider = await request("GET", "/teams/proof-team", { session: OUTSIDER_SESSION, status: 404 });
    assert.equal(outsider.body.type, "team_not_found", "non-member cannot read a team");

    const outsiderList = await request("GET", "/teams", { session: OUTSIDER_SESSION });
    assert.deepEqual(outsiderList.body.teams, [], "non-member lists no teams");

    const memberRead = await request("GET", "/teams/proof-team", { session: MEMBER_SESSION });
    assert.equal(memberRead.body.$id, "proof-team");
    assert.equal(memberRead.body.total, 2, "confirmed memberships count");

    await request("PUT", "/teams/proof-team", { session: MEMBER_SESSION, json: { name: "Nope" }, status: 401 });
    await request("DELETE", "/teams/proof-team", { session: MEMBER_SESSION, status: 401 });
    await request("PUT", "/teams/proof-team/prefs", {
      session: MEMBER_SESSION,
      json: { prefs: { color: "red" } },
      status: 401,
    });

    const prefs = await request("PUT", "/teams/proof-team/prefs", {
      session: OWNER_SESSION,
      json: { prefs: { color: "blue", nested: { enabled: true } } },
    });
    assert.deepEqual(prefs.body, { color: "blue", nested: { enabled: true } });

    const readPrefs = await request("GET", "/teams/proof-team/prefs", { session: MEMBER_SESSION });
    assert.deepEqual(readPrefs.body, { color: "blue", nested: { enabled: true } });

    const renamed = await request("PUT", "/teams/proof-team", {
      session: OWNER_SESSION,
      json: { name: "Proof Team Renamed" },
    });
    assert.equal(renamed.body.name, "Proof Team Renamed");
    assert.equal(renamed.body.total, 2);

    const badPrefs = await request("PUT", "/teams/proof-team/prefs", {
      session: OWNER_SESSION,
      json: { prefs: "bad-string" },
      status: 400,
    });
    assert.equal(badPrefs.body.type, "general_argument_invalid");

    const duplicateTeam = await request("POST", "/teams", {
      key: KEY_A,
      json: { teamId: "proof-team", name: "Duplicate" },
      status: 409,
    });
    assert.equal(duplicateTeam.body.type, "team_already_exists");

    const secondOrganization = await request("POST", "/teams", {
      project: CONSOLE,
      session: credential("proof-console-owner", "proof-console-owner-session"),
      json: { teamId: "proof-org-second", name: "Second Organization" },
      status: 403,
    });
    assert.equal(secondOrganization.body.type, "organization_creation_prohibited");

    const keyTeam = await request("POST", "/teams", {
      key: KEY_A,
      json: { teamId: "proof-team-key", name: "Key Team" },
      status: 201,
    });
    assert.equal(keyTeam.body.total, 0, "a key creates no creator membership");
    assert.equal(
      (await one("SELECT count(*) AS total FROM platform_memberships WHERE project_id = ?1 AND team_id = ?2", A, "proof-team-key"))
        .total,
      0,
      "no membership was written for the key",
    );

    const keyMember = await request("POST", "/teams/proof-team-key/memberships", {
      key: KEY_A,
      json: { email: "key-user@proof.local", roles: ["admin", "editor"], membershipId: "proof-m-key" },
      status: 201,
    });
    assert.equal(keyMember.body.confirm, true);
    assert.notEqual(keyMember.body.joined, "");
    assert.equal(keyMember.body.userId.length > 0, true, "write responses always expose userId");

    await request("POST", "/teams", {
      key: KEY_A,
      json: { teamId: "proof-team-delete", name: "Delete Team" },
      status: 201,
    });
    await request("POST", "/teams/proof-team-delete/memberships", {
      key: KEY_A,
      json: { userId: "proof-outsider", roles: ["developer"], membershipId: "proof-m-delete" },
      status: 201,
    });
    const deleted = await request("DELETE", "/teams/proof-team-delete", { key: KEY_A, status: 204 });
    assert.equal(deleted.body, null);
    assert.equal((await teamCount(A, "proof-team-delete")).total, 0, "team deleted");
    assert.equal(
      (await one("SELECT count(*) AS total FROM platform_memberships WHERE project_id = ?1 AND team_id = ?2", A, "proof-team-delete"))
        .total,
      0,
      "deleting a team with active memberships cascades them",
    );

    passed("team_crud_preferences_and_isolation");
  }

  // ---------------------------------------------------------------------
  // 2. Scope enforcement.
  // ---------------------------------------------------------------------
  {
    const create = await request("POST", "/teams", {
      key: KEY_A_READ,
      json: { teamId: "nope", name: "Nope" },
      status: 401,
    });
    assert.equal(create.body.type, "general_unauthorized_scope");

    const read = await request("GET", "/teams/proof-team", { key: KEY_A_WRITE, status: 401 });
    assert.equal(read.body.type, "general_unauthorized_scope");

    const list = await request("GET", "/teams", { key: KEY_A_USERS, status: 401 });
    assert.equal(list.body.type, "general_unauthorized_scope");

    const membership = await request("GET", "/teams/proof-team/memberships", { key: KEY_A_USERS, status: 401 });
    assert.equal(membership.body.type, "general_unauthorized_scope");

    const self = await request("GET", "/account/memberships", { key: KEY_A, status: 401 });
    assert.equal(self.body.type, "general_unauthorized_scope", "account listings require a session");

    await request("GET", "/teams/proof-team", { key: KEY_A_READ });
    await request("POST", "/teams", { key: KEY_A_WRITE, json: { teamId: "scope-write-team", name: "Scope" }, status: 201 });
    await request("DELETE", "/teams/scope-write-team", { key: KEY_A_WRITE, status: 204 });

    passed("scope_matrix");
  }

  // ---------------------------------------------------------------------
  // 3. Invitation lifecycle: create, resend, role change, collisions.
  // ---------------------------------------------------------------------
  {
    const created = await request("POST", "/teams/proof-team/memberships", {
      session: OWNER_SESSION,
      json: {
        email: "invite-new@proof.local",
        name: "Invited New",
        roles: ["editor"],
        membershipId: "proof-new-member",
        url: "https://proof.local/join?keep=1",
      },
      status: 201,
    });
    assert.equal(created.body.$id, "proof-new-member");
    assert.equal(created.body.confirm, false);
    assert.equal(created.body.joined, "");
    assert.deepEqual(created.body.roles, ["editor"]);
    assert.equal(created.body.teamId, "proof-team");
    assert.notEqual(created.body.userId, "", "invitation responses expose the invitee id");
    assert.equal(created.body.userName, "Invited New");
    assert.equal(created.body.userEmail, "invite-new@proof.local");

    const invitedUser = await one(
      "SELECT id, email, account_profile FROM platform_users WHERE project_id = ?1 AND id = ?2",
      A,
      created.body.userId,
    );
    assert.equal(invitedUser.email, "invite-new@proof.local");
    assert.ok(
      JSON.parse(invitedUser.account_profile).targets.some(
        (target) => target.providerType === "email" && target.identifier === "invite-new@proof.local",
      ),
      "the invitee account receives the email target",
    );
    const first = await membershipRow(A, "proof-new-member");
    assert.equal(first.confirmed, 0);
    assert.match(first.invite_digest, /^[0-9a-f]{64}$/, "invitation digest is SHA-256");
    const firstMail = await one(
      "SELECT revision, destination, digest, state, content FROM platform_team_invite_mail WHERE project_id = ?1 AND membership_id = ?2",
      A,
      "proof-new-member",
    );
    assert.equal(firstMail.state, "pending");
    assert.equal(firstMail.digest, first.invite_digest, "mail row carries the membership digest");
    assert.equal(firstMail.destination, "invite-new@proof.local");
    assert.equal(firstMail.content.includes("proof.local"), false, "the link is sealed, not stored in clear");

    const resent = await request("POST", "/teams/proof-team/memberships", {
      session: OWNER_SESSION,
      json: {
        email: "invite-new@proof.local",
        roles: ["editor"],
        url: "https://proof.local/join?keep=1",
      },
      status: 201,
    });
    assert.equal(resent.body.$id, "proof-new-member", "resend keeps the membership id");
    const second = await membershipRow(A, "proof-new-member");
    assert.notEqual(second.invite_digest, first.invite_digest, "resend rotates the secret");
    const secondMail = await one(
      "SELECT revision, digest FROM platform_team_invite_mail WHERE project_id = ?1 AND membership_id = ?2",
      A,
      "proof-new-member",
    );
    assert.equal(secondMail.digest, second.invite_digest);
    assert.notEqual(secondMail.revision, firstMail.revision, "mail revision changes");

    const roleChange = await request("PATCH", "/teams/proof-team/memberships/proof-new-member", {
      session: OWNER_SESSION,
      json: { roles: ["billing"] },
    });
    assert.deepEqual(roleChange.body.roles, ["billing"]);
    assert.notEqual(roleChange.body.userId, "", "role write responses keep userId");

    const resendKeepsRoles = await request("POST", "/teams/proof-team/memberships", {
      session: OWNER_SESSION,
      json: {
        email: "invite-new@proof.local",
        roles: ["editor"],
        url: "https://proof.local/join?keep=1",
      },
      status: 201,
    });
    assert.deepEqual(resendKeepsRoles.body.roles, ["billing"], "resend does not overwrite pending roles");

    const confirmedCollision = await request("POST", "/teams/proof-team/memberships", {
      session: OWNER_SESSION,
      json: {
        email: "member@proof.local",
        roles: ["developer"],
        url: "https://proof.local/join",
      },
      status: 409,
    });
    assert.equal(confirmedCollision.body.type, "membership_already_confirmed");

    const duplicateId = await request("POST", "/teams/proof-team/memberships", {
      key: KEY_A,
      json: {
        email: "duplicate@proof.local",
        roles: ["developer"],
        membershipId: "proof-m-member",
      },
      status: 409,
    });
    assert.equal(duplicateId.body.type, "membership_already_exists");
    assert.equal(
      (
        await one(
          "SELECT count(*) AS total FROM platform_users WHERE project_id = ?1 AND email = ?2",
          A,
          "duplicate@proof.local",
        )
      ).total,
      0,
      "a refused duplicate membership leaves no invitee account behind",
    );

    const keyDuplicate = await request("POST", "/teams/proof-team-key/memberships", {
      key: KEY_A,
      json: { email: "key-user@proof.local", roles: ["admin"] },
      status: 409,
    });
    assert.equal(keyDuplicate.body.type, "membership_already_confirmed");

    const disabled = await request("POST", "/teams/proof-noinvite-team/memberships", {
      project: NOINVITES,
      session: credential("proof-noinvite-owner", "proof-noinvite-session"),
      json: {
        email: "blocked@proof.local",
        roles: ["developer"],
        url: "https://proof.local/join",
      },
      status: 501,
    });
    assert.equal(disabled.body.type, "user_auth_method_unsupported");

    const keyBypassesInvites = await request("POST", "/teams/proof-noinvite-team/memberships", {
      project: NOINVITES,
      key: KEY_NOINVITES,
      json: { email: "key-bypass@proof.local", roles: ["developer"], membershipId: "proof-m-bypass" },
      status: 201,
    });
    assert.equal(keyBypassesInvites.body.confirm, true, "an API key bypasses the invites policy");

    const badUrl = await request("POST", "/teams/proof-team/memberships", {
      key: KEY_A,
      json: { email: "bad-url@proof.local", roles: ["developer"], url: "https://example.com/join" },
      status: 400,
    });
    assert.equal(badUrl.body.type, "general_argument_invalid", "keys still validate a supplied URL");

    const missingRoles = await request("POST", "/teams/proof-team/memberships", {
      key: KEY_A,
      json: { email: "no-roles@proof.local", url: "https://proof.local/join" },
      status: 400,
    });
    assert.equal(missingRoles.body.type, "general_argument_invalid", "roles is required");

    passed("invitation_create_resend_and_collisions");
  }

  // ---------------------------------------------------------------------
  // 4. Invitation acceptance, replay and stale/voided refusals.
  // ---------------------------------------------------------------------
  {
    const accepted = await request("PATCH", "/teams/proof-team/memberships/proof-pending/status", {
      json: { userId: "proof-invitee", secret: PENDING_SECRET },
    });
    assert.equal(accepted.body.confirm, true);
    assert.notEqual(accepted.body.joined, "");
    assert.equal(accepted.body.userId, "proof-invitee", "accept responses expose userId");
    assert.equal(accepted.body.$id, "proof-pending");
    assert.match(accepted.headers.get("set-cookie") ?? "", /a_session_teams-proof-a=/);

    const row = await membershipRow(A, "proof-pending");
    assert.equal(row.confirmed, 1);
    const session = await one(
      "SELECT count(*) AS total FROM platform_sessions WHERE project_id = ?1 AND user_id = ?2",
      A,
      "proof-invitee",
    );
    assert.equal(session.total, 1, "a guest acceptance creates a session");
    const invitee = await one(
      "SELECT email, account_profile FROM platform_users WHERE project_id = ?1 AND id = ?2",
      A,
      "proof-invitee",
    );
    assert.equal(invitee.email, "invitee@proof.local");
    const inviteeProfile = JSON.parse(invitee.account_profile);
    assert.equal(inviteeProfile.emailVerification, true);
    assert.ok(
      inviteeProfile.targets.every((target) => target.providerType === "email"),
      "claiming keeps the proven email target and drops the rest",
    );

    const replay = await request("PATCH", "/teams/proof-team/memberships/proof-pending/status", {
      json: { userId: "proof-invitee", secret: PENDING_SECRET },
      status: 409,
    });
    assert.equal(replay.body.type, "membership_already_confirmed");

    const wrong = await request("PATCH", "/teams/proof-team/memberships/proof-wrong/status", {
      json: { userId: "proof-wrong-user", secret: "not-the-secret" },
      status: 401,
    });
    assert.equal(wrong.body.type, "team_invalid_secret");

    const voided = await request("PATCH", "/teams/proof-team/memberships/proof-voided/status", {
      json: { userId: "proof-voided-user", secret: "any-secret" },
      status: 401,
    });
    assert.equal(voided.body.type, "team_invalid_secret", "a voided (address-changed) invitation is refused");

    const moved = await request("PATCH", "/users/proof-moved/email", {
      key: KEY_A,
      json: { email: "moved-after@proof.local" },
    });
    assert.equal(moved.body.email, "moved-after@proof.local");
    const movedRow = await membershipRow(A, "proof-moved");
    assert.equal(movedRow.invite_digest, null, "an address change voids the pending digest");
    const stale = await request("PATCH", "/teams/proof-team/memberships/proof-moved/status", {
      json: { userId: "proof-moved", secret: MOVED_SECRET },
      status: 401,
    });
    assert.equal(stale.body.type, "team_invalid_secret", "an invite to the previous address is refused");
    assert.equal((await membershipRow(A, "proof-moved")).confirmed, 0);

    const unknownTeam = await request("PATCH", "/teams/proof-team-missing/memberships/proof-wrong/status", {
      json: { userId: "proof-wrong-user", secret: WRONG_SECRET },
      status: 404,
    });
    assert.equal(unknownTeam.body.type, "team_not_found", "the team is resolved before the mismatch");

    const mismatchTeam = await request("PATCH", "/teams/proof-team-self/memberships/proof-wrong/status", {
      project: A,
      json: { userId: "proof-wrong-user", secret: WRONG_SECRET },
      status: 404,
    });
    assert.equal(mismatchTeam.body.type, "team_membership_mismatch");

    const mismatchUser = await request("PATCH", "/teams/proof-team/memberships/proof-wrong/status", {
      json: { userId: "proof-outsider", secret: WRONG_SECRET },
      status: 401,
    });
    assert.equal(mismatchUser.body.type, "team_invite_mismatch");

    const both = await request("PATCH", "/teams/proof-team/memberships/proof-both/status", {
      json: { userId: "proof-both", secret: BOTH_SECRET },
      status: 401,
    });
    assert.equal(both.body.type, "user_unauthorized", "both addresses require a signed-in acceptance");
    assert.equal(both.body.message, "Sign in to accept this invitation.");

    const bothSession = await request("PATCH", "/teams/proof-team/memberships/proof-both/status", {
      session: credential("proof-both", "proof-both-session"),
      json: { userId: "proof-both", secret: BOTH_SECRET },
    });
    assert.equal(bothSession.body.confirm, true, "a signed-in invitee may accept with both addresses");
    const bothProfile = await one(
      "SELECT account_profile FROM platform_users WHERE project_id = ?1 AND id = ?2",
      A,
      "proof-both",
    );
    assert.equal(JSON.parse(bothProfile.account_profile).emailVerification, false);
    assert.equal(JSON.parse(bothProfile.account_profile).phoneVerification, false);

    const phoneAccepted = await request("PATCH", "/teams/proof-team/memberships/proof-phone/status", {
      json: { userId: "proof-phone-user", secret: PHONE_SECRET },
    });
    assert.equal(phoneAccepted.body.confirm, true);
    assert.match(phoneAccepted.headers.get("set-cookie") ?? "", /a_session_teams-proof-a=/);
    const phoneProfile = await one(
      "SELECT email, account_profile FROM platform_users WHERE project_id = ?1 AND id = ?2",
      A,
      "proof-phone-user",
    );
    assert.equal(phoneProfile.email, null, "the unproven email column stays empty");
    const phoneAccount = JSON.parse(phoneProfile.account_profile);
    assert.equal(phoneAccount.phoneVerification, true);
    assert.equal(phoneAccount.emailVerification, false);
    assert.ok(
      phoneAccount.targets.every((target) => target.providerType === "sms"),
      "claiming by phone keeps only the proven phone target",
    );
    const phoneSession = await one(
      "SELECT response FROM platform_sessions WHERE project_id = ?1 AND user_id = ?2",
      A,
      "proof-phone-user",
    );
    assert.equal(JSON.parse(phoneSession.response).provider, "phone");

    const emptySecret = await request("PATCH", "/teams/proof-team/memberships/proof-wrong/status", {
      json: { userId: "proof-wrong-user", secret: "" },
      status: 400,
    });
    assert.equal(emptySecret.body.type, "general_argument_invalid");

    passed("invitation_accept_replay_and_stale_refusals");
  }

  // ---------------------------------------------------------------------
  // 5. Membership privacy in reads and writes.
  // ---------------------------------------------------------------------
  {
    const list = await request("GET", "/teams/proof-private-team/memberships", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
    });
    const byId = Object.fromEntries(list.body.memberships.map((membership) => [membership.$id, membership]));
    assert.equal(byId["proof-m-private-member"].userId, "", "foreign userId is hidden");
    assert.equal(byId["proof-m-private-member"].userName, "", "foreign userName is hidden");
    assert.equal(byId["proof-m-private-member"].userEmail, "", "foreign userEmail is hidden");
    assert.equal(byId["proof-m-private-owner"].userId, "proof-private-owner", "own userId stays visible");
    assert.equal(byId["proof-m-private-owner"].userName, "Private Owner", "own userName stays visible");

    const foreign = await request("GET", "/teams/proof-private-team/memberships/proof-m-private-member", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
    });
    assert.equal(foreign.body.userId, "");
    assert.equal(foreign.body.userName, "");

    const own = await request("GET", "/teams/proof-private-team/memberships/proof-m-private-owner", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
    });
    assert.equal(own.body.userId, "proof-private-owner");

    const invited = await request("POST", "/teams/proof-private-team/memberships", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
      json: {
        email: "private-new@proof.local",
        name: "Private New",
        roles: ["editor"],
        membershipId: "proof-m-private-new",
        url: "https://proof.local/join",
      },
      status: 201,
    });
    assert.notEqual(invited.body.userId, "", "write responses keep userId under privacy");
    assert.equal(invited.body.userName, "", "write responses hide a foreign name");
    assert.equal(invited.body.userEmail, "", "write responses hide a foreign email");

    const updated = await request("PATCH", "/teams/proof-private-team/memberships/proof-m-private-new", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
      json: { roles: ["billing"] },
    });
    assert.notEqual(updated.body.userId, "");
    assert.equal(updated.body.userName, "");
    assert.equal(updated.body.userEmail, "");

    const server = await request("GET", `/users/${invited.body.userId}/memberships`, {
      project: PRIVATE,
      key: KEY_PRIVATE,
    });
    assert.equal(server.body.memberships[0].userId, invited.body.userId, "the user listing reveals the target");
    assert.equal(server.body.memberships[0].userName, "Private New");
    assert.equal(server.body.memberships[0].userEmail, "private-new@proof.local");

    const account = await request("GET", "/account/memberships", {
      project: PRIVATE,
      session: credential("proof-private-owner", "proof-private-owner-session"),
    });
    const accountRow = account.body.memberships.find((membership) => membership.$id === "proof-m-private-owner");
    assert.equal(accountRow.userId, "proof-private-owner");
    assert.equal(accountRow.userName, "Private Owner");
    assert.equal(accountRow.userEmail, "private-owner@proof.local");
    assert.equal(accountRow.userPhone, "", "the account listing clears phone");
    assert.equal(accountRow.userAccessedAt, "", "the account listing clears accessedAt");
    assert.equal(accountRow.mfa, false);

    passed("membership_privacy_reads_and_writes");
  }

  // ---------------------------------------------------------------------
  // 6. Role/permission matrix, including the console organization header.
  // ---------------------------------------------------------------------
  {
    const consoleOwner = credential("proof-console-owner", "proof-console-owner-session");
    const consoleOther = credential("proof-console-other", "proof-console-other-session");
    const organization = { "x-appwrite-organization": "proof-org" };

    await request("GET", "/teams/proof-org", { project: CONSOLE, session: consoleOther });
    const consoleList = await request("GET", "/teams/proof-org/memberships", {
      project: CONSOLE,
      session: consoleOther,
    });
    const consoleRows = Object.fromEntries(consoleList.body.memberships.map((membership) => [membership.$id, membership]));
    assert.equal(consoleRows["proof-m-console-owner"].userId, "proof-console-owner");
    assert.equal(consoleRows["proof-m-console-owner"].userName, "Console Owner", "console privacy defaults are visible");
    assert.equal(consoleRows["proof-m-console-owner"].userEmail, "console-owner@proof.local");
    assert.equal(consoleRows["proof-m-console-other"].userId, "proof-console-other");
    const devRoles = await request("PATCH", "/teams/proof-org/memberships/proof-m-console-owner", {
      project: CONSOLE,
      session: consoleOther,
      headers: organization,
      json: { roles: ["owner"] },
      status: 401,
    });
    assert.equal(devRoles.body.message, "User is not allowed to modify roles");

    const devInvite = await request("POST", "/teams/proof-org/memberships", {
      project: CONSOLE,
      session: consoleOther,
      headers: organization,
      json: {
        email: "dev-invite@proof.local",
        roles: ["owner"],
        url: "http://localhost/join",
      },
      status: 401,
    });
    assert.equal(devInvite.body.message, "User is not allowed to send invitations for this team");

    const devName = await request("PUT", "/teams/proof-org", {
      project: CONSOLE,
      session: consoleOther,
      headers: organization,
      json: { name: "Developer Rename" },
      status: 401,
    });
    assert.equal(devName.body.type, "user_unauthorized");

    const devDelete = await request("DELETE", "/teams/proof-org", {
      project: CONSOLE,
      session: consoleOther,
      headers: organization,
      status: 401,
    });
    assert.equal(devDelete.body.type, "user_unauthorized");

    const ownerUpdate = await request("PATCH", "/teams/proof-org/memberships/proof-m-console-other", {
      project: CONSOLE,
      session: consoleOwner,
      headers: organization,
      json: { roles: ["billing"] },
    });
    assert.deepEqual(ownerUpdate.body.roles, ["billing"]);

    const ownerInvite = await request("POST", "/teams/proof-org/memberships", {
      project: CONSOLE,
      session: consoleOwner,
      headers: organization,
      json: {
        email: "owner-invite@proof.local",
        roles: ["developer"],
        url: "http://localhost/join",
      },
      status: 201,
    });
    assert.equal(ownerInvite.body.confirm, false);

    const outsider = await request("GET", "/teams/proof-org", {
      project: CONSOLE,
      session: credential("proof-console-outsider", "proof-console-outsider-session"),
      status: 404,
    });
    assert.equal(outsider.body.type, "team_not_found", "a console user outside the team sees nothing");

    // A member may always remove their own membership, and only their own.
    const foreignDelete = await request("DELETE", "/teams/proof-team-self/memberships/proof-m-self-owner", {
      session: MEMBER_SESSION,
      status: 401,
    });
    assert.equal(foreignDelete.body.type, "user_unauthorized");
    await request("DELETE", "/teams/proof-team-self/memberships/proof-m-self-member", {
      session: MEMBER_SESSION,
      status: 204,
    });
    const left = await request("GET", "/teams/proof-team-self", { session: MEMBER_SESSION, status: 404 });
    assert.equal(left.body.type, "team_not_found", "the removed member loses read access");

    // Non-console teams keep a console-only owner guard.
    const nonConsoleTeam = await request("POST", "/teams", {
      key: KEY_A,
      json: { teamId: "proof-team-owner-guard", name: "Owner Guard" },
      status: 201,
    });
    assert.equal(nonConsoleTeam.body.total, 0);
    await request("POST", "/teams/proof-team-owner-guard/memberships", {
      key: KEY_A,
      json: { userId: "proof-outsider", roles: ["owner"], membershipId: "proof-m-nonconsole-owner" },
      status: 201,
    });
    const demoted = await request("PATCH", "/teams/proof-team-owner-guard/memberships/proof-m-nonconsole-owner", {
      key: KEY_A,
      json: { roles: ["developer"] },
    });
    assert.deepEqual(demoted.body.roles, ["developer"], "the last-owner guard is console-only");

    passed("role_permission_matrix");
  }

  // ---------------------------------------------------------------------
  // 7. Console last-owner protection, pending owners excluded.
  // ---------------------------------------------------------------------
  {
    const downgrade = await request("PATCH", "/teams/proof-org-last/memberships/proof-m-last-owner", {
      project: CONSOLE,
      session: credential("proof-last-owner", "proof-last-owner-session"),
      json: { roles: ["developer"] },
      status: 400,
    });
    assert.equal(downgrade.body.type, "membership_downgrade_prohibited");
    assert.equal(downgrade.body.message, "There must be at least one owner in the organization.");

    const deletion = await request("DELETE", "/teams/proof-org-last/memberships/proof-m-last-owner", {
      project: CONSOLE,
      session: credential("proof-last-owner", "proof-last-owner-session"),
      status: 400,
    });
    assert.equal(deletion.body.type, "membership_deletion_prohibited");

    const keyDowngrade = await request("PATCH", "/teams/proof-org-last/memberships/proof-m-last-owner", {
      project: CONSOLE,
      key: KEY_CONSOLE,
      json: { roles: ["developer"] },
      status: 400,
    });
    assert.equal(keyDowngrade.body.type, "membership_downgrade_prohibited", "keys cannot remove the last owner");

    const keyDeletion = await request("DELETE", "/teams/proof-org-last/memberships/proof-m-last-owner", {
      project: CONSOLE,
      key: KEY_CONSOLE,
      status: 400,
    });
    assert.equal(keyDeletion.body.type, "membership_deletion_prohibited");

    const pendingRole = await request("PATCH", "/teams/proof-org-last/memberships/proof-m-last-pending", {
      project: CONSOLE,
      session: credential("proof-last-owner", "proof-last-owner-session"),
      json: { roles: ["billing"] },
    });
    assert.deepEqual(pendingRole.body.roles, ["billing"], "a pending owner may be changed");

    const pendingDelete = await request("DELETE", "/teams/proof-org-last/memberships/proof-m-last-pending", {
      project: CONSOLE,
      session: credential("proof-last-owner", "proof-last-owner-session"),
      status: 204,
    });
    assert.equal(pendingDelete.body, null, "a pending owner may be revoked");

    assert.deepEqual(await owners(CONSOLE, "proof-org-last"), [{ id: "proof-m-last-owner" }]);
    const kept = await membershipRow(CONSOLE, "proof-m-last-owner");
    assert.deepEqual(JSON.parse(kept.roles), ["owner"]);

    // Owner actions still work with the organization header.
    await request("PUT", "/teams/proof-org-last", {
      project: CONSOLE,
      session: credential("proof-last-owner", "proof-last-owner-session"),
      headers: { "x-appwrite-organization": "proof-org-last" },
      json: { name: "Proof Organization Renamed" },
    });

    passed("console_last_owner_protection");
  }

  // ---------------------------------------------------------------------
  // 8. Concurrent owner removals keep one confirmed owner.
  // ---------------------------------------------------------------------
  {
    const key = KEY_CONSOLE;
    const raceA = credential("proof-race-a", "proof-race-a-session");
    const raceB = credential("proof-race-b", "proof-race-b-session");
    const race = async (team, first, second, successFirst, successSecond) => {
      assert.equal((await owners(CONSOLE, team)).length, 2, team + " starts with two owners");
      const [a, b] = await Promise.all([send(...first), send(...second)]);
      const accepted = (a.status === successFirst && b.status === 400) || (b.status === successSecond && a.status === 400);
      assert.ok(
        accepted,
        `${team}: exactly one concurrent owner change succeeds (${a.status}/${b.status})`,
      );
      const remaining = await owners(CONSOLE, team);
      assert.equal(remaining.length, 1, `${team}: exactly one owner remains`);
      const events = await one(
        "SELECT count(*) AS total FROM platform_outbox WHERE project_id = ?1 AND event LIKE ?2",
        CONSOLE,
        `teams.${team}.memberships.%`,
      );
      assert.equal(events.total, 1, `${team}: only the accepted mutation wrote an event`);
      return remaining[0].id;
    };

    await race(
      "proof-race-1",
      ["PATCH", "/teams/proof-race-1/memberships/proof-race-1-a", { project: CONSOLE, key, json: { roles: ["developer"] } }],
      [
        "DELETE",
        "/teams/proof-race-1/memberships/proof-race-1-b",
        { project: CONSOLE, session: raceB },
      ],
      200,
      204,
    );

    await race(
      "proof-race-2",
      ["PATCH", "/teams/proof-race-2/memberships/proof-race-2-a", { project: CONSOLE, key, json: { roles: ["developer"] } }],
      ["PATCH", "/teams/proof-race-2/memberships/proof-race-2-b", { project: CONSOLE, key, json: { roles: ["developer"] } }],
      200,
      200,
    );

    await race(
      "proof-race-3",
      ["DELETE", "/teams/proof-race-3/memberships/proof-race-3-a", { project: CONSOLE, session: raceA }],
      ["DELETE", "/teams/proof-race-3/memberships/proof-race-3-b", { project: CONSOLE, session: raceB }],
      204,
      204,
    );

    const survivor = await race(
      "proof-race-4",
      ["PATCH", "/teams/proof-race-4/memberships/proof-race-4-a", { project: CONSOLE, session: raceA, json: { roles: ["developer"] } }],
      ["DELETE", "/teams/proof-race-4/memberships/proof-race-4-b", { project: CONSOLE, session: raceB }],
      200,
      204,
    );
    assert.ok(["proof-race-4-a", "proof-race-4-b"].includes(survivor));

    passed("concurrent_owner_removals_keep_an_owner");
  }

  // ---------------------------------------------------------------------
  // 9. Team logs: one audit per accepted mutation, none for refusals.
  // ---------------------------------------------------------------------
  {
    const team = "proof-team-logs";
    await request("POST", "/teams", {
      session: OWNER_SESSION,
      json: { teamId: team, name: "Logs Team" },
      status: 201,
    });
    await request("PUT", `/teams/${team}`, { session: OWNER_SESSION, json: { name: "Logs Team Renamed" } });
    await request("PUT", `/teams/${team}/prefs`, { session: OWNER_SESSION, json: { prefs: { log: true } } });
    const invited = await request("POST", `/teams/${team}/memberships`, {
      session: OWNER_SESSION,
      json: {
        email: "logs-invite@proof.local",
        roles: ["developer"],
        url: "https://proof.local/join",
      },
      status: 201,
    });
    await request("PATCH", `/teams/${team}/memberships/${invited.body.$id}`, {
      session: OWNER_SESSION,
      json: { roles: ["editor"] },
    });
    await request("DELETE", `/teams/${team}/memberships/${invited.body.$id}`, {
      session: OWNER_SESSION,
      status: 204,
    });
    await request("DELETE", `/teams/${team}`, { session: OWNER_SESSION, status: 204 });

    const logs = await outbox(A, `AND (event LIKE 'teams.${team}%' OR audit_resource = 'team/${team}')`);
    const sequence = logs.map((entry) => [entry.audit_event, entry.audit_resource, entry.actor_id]);
    assert.deepEqual(sequence, [
      ["team.create", `team/${team}`, "proof-owner"],
      ["team.update", `team/${team}`, "proof-owner"],
      ["team.update", `team/${team}`, "proof-owner"],
      ["membership.create", `team/${team}`, "proof-owner"],
      ["membership.update", `team/${team}`, "proof-owner"],
      ["membership.delete", `team/${team}`, "proof-owner"],
      ["team.delete", `team/${team}`, "proof-owner"],
    ]);
    assert.deepEqual(
      logs.map((entry) => entry.event.split(".").slice(0, 2).join(".")),
      Array(7).fill(`teams.${team}`),
    );
    assert.equal(JSON.parse(logs[0].payload).name, "Logs Team", "create event carries the created team");
    assert.deepEqual(JSON.parse(logs[1].payload).name, "Logs Team Renamed", "update event matches the row");
    assert.deepEqual(JSON.parse(logs[2].payload), { log: true }, "prefs event carries the preferences object");
    assert.equal(JSON.parse(logs[3].payload).confirm, false, "create event carries the pending membership");
    assert.equal(JSON.parse(logs[3].payload).teamName, "Logs Team Renamed");
    assert.equal(JSON.parse(logs[3].payload).mfa, false, "write events use the model defaults");
    assert.deepEqual(JSON.parse(logs[4].payload).roles, ["editor"], "role event matches the row");
    assert.equal(JSON.parse(logs[5].payload).userId, invited.body.userId, "delete event keeps the user id");
    assert.equal(JSON.parse(logs[5].payload).userName, "", "delete event has no derived user name");
    assert.equal(JSON.parse(logs[5].payload).teamName, "", "delete event has no derived team name");
    assert.equal((await teamCount(A, team)).total, 0, "the team row is gone but its delete audit remains");

    const accepted = (await outbox(A)).find(
      (entry) => entry.event === `teams.proof-team.memberships.proof-pending.update.status`,
    );
    assert.ok(accepted, "guest acceptance wrote its event");
    assertEvent(accepted, {
      audit_event: "membership.update",
      audit_resource: "team/proof-team",
      actor_id: "",
    });
    assert.equal(JSON.parse(accepted.payload).confirm, true);

    const before = (await outbox(A)).length;
    const refusedRename = await request("PUT", "/teams/proof-team", {
      session: MEMBER_SESSION,
      json: { name: "Refused" },
      status: 401,
    });
    assert.equal(refusedRename.body.type, "user_unauthorized");
    await request("PATCH", "/teams/proof-team/memberships/proof-pending/status", {
      json: { userId: "proof-invitee", secret: PENDING_SECRET },
      status: 409,
    });
    assert.equal((await outbox(A)).length, before, "refused mutations do not write events");

    passed("team_logs_and_event_atomicity");
  }

  process.stdout.write(
    JSON.stringify({
      suite: "teams-lifecycle-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }) + "\n",
  );
}

try {
  db = await runtime.getD1Database("PLATFORM");
  await run();
} finally {
  await runtime.dispose();
}