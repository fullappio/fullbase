// Abuse and rate-limit proof.
//
// Boots the Worker on a freshly migrated local D1 and exercises the limits the
// reference declares in `tests/e2e/General/AbuseTest.php`:
//   - per-IP registration limit (10/h) and the 100x increased-limit project
//   - per-project account/email limits (the same address in two projects)
//   - per-user limits with the same user ID in two projects (MFA challenges)
//   - failed-attempt lockout, release on a successful sign in, and the window
//     rollover that clears a lockout
//   - a trusted project key is exempt from the throughput limits
//   - GraphQL's per-IP minute window (60/min)
//   - the reference 429 payload and the Retry-After / X-RateLimit-* headers
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/abuse-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-abuse-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256 } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node abuse-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "abuse-a";
const projectB = "abuse-b";
const boost = "abuse-boost";
const password = "Synthetic-pass-1234";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "abuse-proof:" + scenario, status: "passed" });

rmSync(dataDirectory, { recursive: true, force: true });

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
    queueProducers: { EVENTS: "abuse-proof-events" },
    queueConsumers: { "abuse-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-abuse-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "enabled",
      _APP_OPTIONS_ABUSE_INCREASED_LIMIT_PROJECTS: boost,
    },
  }),
);

const keys = {
  [projectA]: "standard_abuse_operator_a",
  [projectB]: "standard_abuse_operator_b",
  [boost]: "standard_abuse_operator_boost",
};

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const project of [projectA, projectB, boost]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
      project,
    );
    const secret = keys[project];
    await exec(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,?,?,?,0)",
      project,
      sha256(secret),
      JSON.stringify(["users.read", "users.write", "sessions.write", "project.read", "graphql"]),
      null,
      `operator-${project}`,
      JSON.stringify({ $id: `operator-${project}`, name: "operator", accessedAt: "", sdks: [] }),
    );
  }

  async function request(method, path, options = {}) {
    const { project = projectA, key, session, ip, body, headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (session) merged["x-appwrite-session"] = session;
    if (ip) merged["cf-connecting-ip"] = ip;
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
    const text = await response.text();
    let json = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {
      json = null;
    }
    return { status: response.status, headers: response.headers, text, json };
  }

  function expect(response, status, type, label) {
    assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
    if (type) {
      assert.equal(response.json?.type, type, `${label}: expected type ${type}, got ${JSON.stringify(response.json)}`);
    }
    passed(label);
    return response;
  }

  const rateLimited = (response, label, windowSeconds = 3600) => {
    expect(response, 429, "general_rate_limit_exceeded", label);
    assert.equal(
      response.json.message,
      "Rate limit for the current endpoint has been exceeded. Please try again after some time.",
      `${label}: reference message`,
    );
    assert.equal(response.json.code, 429, `${label}: code`);
    const retry = Number(response.headers.get("retry-after"));
    assert.ok(Number.isInteger(retry) && retry > 0 && retry <= windowSeconds, `${label}: retry-after ${retry}`);
    assert.equal(response.headers.get("x-ratelimit-remaining"), "0", `${label}: remaining`);
    const reset = Number(response.headers.get("x-ratelimit-reset"));
    const now = Math.floor(Date.now() / 1000);
    assert.ok(Number.isInteger(reset) && reset >= now && reset <= now + windowSeconds + 5, `${label}: reset ${reset}`);
    return response;
  };

  const sessionFrom = (response) => {
    const fallback = response.headers.get("x-fallback-cookies");
    assert.ok(fallback, "the sign in did not return X-Fallback-Cookies");
    const parsed = JSON.parse(fallback);
    const values = Object.values(parsed);
    assert.equal(values.length, 1, "one session cookie expected");
    return values[0];
  };

  let userSequence = 0;
  async function createUser(project, userId, email) {
    const response = await request("POST", "/v1/users", {
      project,
      key: keys[project],
      body: { userId, email, password, name: "Abuse fixture" },
    });
    expect(response, 201, null, `user_created_${project}_${userId}`);
    return response.json;
  }

  async function login(project, email, secret, ip) {
    return request("POST", "/v1/account/sessions/email", {
      project,
      ip,
      body: { email, password: secret },
    });
  }

  // ---- per-IP registration limit -----------------------------------------

  const registrationIp = "198.51.100.10";
  let lastRegistration = null;
  for (let index = 0; index < 10; index += 1) {
    userSequence += 1;
    lastRegistration = await request("POST", "/v1/account", {
      ip: registrationIp,
      body: {
        userId: `abuse-reg-${userSequence}`,
        email: `abuse-reg-${userSequence}@example.com`,
        password,
        name: "Registration fixture",
      },
    });
    expect(lastRegistration, 201, null, `registration_${index + 1}_allowed`);
    assert.equal(lastRegistration.headers.get("x-ratelimit-limit"), "10", "registration limit header");
  }
  assert.equal(lastRegistration.headers.get("x-ratelimit-remaining"), "0", "the tenth registration exhausted the window");
  rateLimited(
    await request("POST", "/v1/account", {
      ip: registrationIp,
      body: {
        userId: "abuse-reg-overflow",
        email: "abuse-reg-overflow@example.com",
        password,
        name: "Registration fixture",
      },
    }),
    "registration_eleventh_refused",
  );

  expect(
    await request("POST", "/v1/account", {
      ip: "198.51.100.11",
      body: {
        userId: "abuse-reg-other-ip",
        email: "abuse-reg-other-ip@example.com",
        password,
        name: "Registration fixture",
      },
    }),
    201,
    null,
    "registration_another_ip_allowed",
  );
  // The reference keys the signup limit by URL and IP, not by project: the
  // same address cannot buy a fresh 10 registrations on another project.
  rateLimited(
    await request("POST", "/v1/account", {
      project: projectB,
      ip: registrationIp,
      body: {
        userId: "abuse-reg-other-project",
        email: "abuse-reg-other-project@example.com",
        password,
        name: "Registration fixture",
      },
    }),
    "registration_shared_across_projects",
  );
  expect(
    await request("POST", "/v1/account", {
      key: keys[projectA],
      ip: registrationIp,
      body: {
        userId: "abuse-reg-trusted-key",
        email: "abuse-reg-trusted-key@example.com",
        password,
        name: "Registration fixture",
      },
    }),
    201,
    null,
    "registration_trusted_key_exempt",
  );

  // ---- the increased-limit project ---------------------------------------

  let boosted = null;
  for (let index = 0; index < 11; index += 1) {
    userSequence += 1;
    boosted = await request("POST", "/v1/account", {
      project: boost,
      ip: registrationIp,
      body: {
        userId: `abuse-boost-${userSequence}`,
        email: `abuse-boost-${userSequence}@example.com`,
        password,
        name: "Boost fixture",
      },
    });
    assert.notEqual(boosted.status, 429, `boosted registration ${index + 1} stays within the increased limit`);
  }
  assert.equal(boosted.status, 201, boosted.text);
  const firstBoost = await request("POST", "/v1/account", {
    project: boost,
    ip: "198.51.100.12",
    body: {
      userId: "abuse-boost-header",
      email: "abuse-boost-header@example.com",
      password,
      name: "Boost fixture",
    },
  });
  expect(firstBoost, 201, null, "boosted_project_accepts");
  assert.equal(firstBoost.headers.get("x-ratelimit-limit"), "1000", "the configured project gets a 100x limit");

  // ---- per-project email limits and failed-attempt release ---------------

  const sharedEmail = "shared.abuse@example.com";
  await createUser(projectA, "abuse-login", sharedEmail);
  await createUser(projectB, "abuse-login", sharedEmail);
  const loginIp = "198.51.100.20";

  for (let index = 0; index < 9; index += 1) {
    const wrong = await login(projectA, sharedEmail, "Wrong-password-1234", loginIp);
    expect(wrong, 401, "user_invalid_credentials", `login_failure_${index + 1}_allowed`);
    if (index === 8) {
      assert.equal(wrong.headers.get("x-ratelimit-limit"), "10", "the email limit is the closest limit");
      assert.equal(wrong.headers.get("x-ratelimit-remaining"), "1", "one sign in left before the email lockout");
    }
  }

  // A successful sign in gives its reservation back, so the next failure is not
  // refused: without the release the tenth hit would already lock the address.
  const accepted = await login(projectA, sharedEmail, password, loginIp);
  expect(accepted, 201, null, "login_success_releases_failed_attempt");
  const afterRelease = await login(projectA, sharedEmail, "Wrong-password-1234", loginIp);
  expect(afterRelease, 401, "user_invalid_credentials", "failure_after_release_allowed");
  rateLimited(await login(projectA, sharedEmail, "Wrong-password-1234", loginIp), "email_locked_after_ten_failures");
  rateLimited(
    await login(projectA, sharedEmail.toUpperCase(), "Wrong-password-1234", loginIp),
    "email_limit_ignores_case",
  );

  const otherProject = await login(projectB, sharedEmail, password, "198.51.100.21");
  expect(otherProject, 201, null, "another_project_keeps_its_email_quota");

  // ---- the per-IP failure cap --------------------------------------------

  const sprayIp = "198.51.100.30";
  for (let index = 0; index < 100; index += 1) {
    const wrong = await login(projectA, `unknown-${index}@example.com`, "Wrong-password-1234", sprayIp);
    assert.equal(wrong.status, 401, `spray failure ${index + 1} stays within the per-IP limit: ${wrong.text}`);
  }

  // The victim account never failed, so only the per-IP counter can refuse it.
  const victimEmail = "ip.victim@example.com";
  await createUser(projectA, "abuse-ip-victim", victimEmail);
  rateLimited(await login(projectA, victimEmail, password, sprayIp), "ip_failure_cap_refuses_valid_login");
  const freshIp = await login(projectA, victimEmail, password, "198.51.100.31");
  expect(freshIp, 201, null, "refused_attempts_do_not_spend_the_account_quota");

  // Rolling the window is what time does at the boundary; the next window has
  // its own rows, so the same IP starts clean. Expired rows are what `prune`
  // deletes, so removing them models the boundary without waiting an hour.
  await exec("DELETE FROM platform_auth_attempts WHERE project_id=?", projectA);
  expect(
    await login(projectA, victimEmail, password, sprayIp),
    201,
    null,
    "lockout_cleared_on_window_rollover",
  );

  // ---- the per-user MFA challenge limit ----------------------------------

  const mfaUser = "abuse-mfa";
  await createUser(projectA, mfaUser, "abuse-mfa@example.com");
  await createUser(projectB, mfaUser, "abuse-mfa-b@example.com");
  const mfaLogin = await login(projectA, "abuse-mfa@example.com", password, "198.51.100.40");
  expect(mfaLogin, 201, null, "mfa_user_signed_in");
  const mfaSession = sessionFrom(mfaLogin);

  let lastChallenge = null;
  for (let index = 0; index < 10; index += 1) {
    lastChallenge = await request("POST", "/v1/account/mfa/challenges", {
      session: mfaSession,
      ip: "198.51.100.40",
      body: { factor: "totp" },
    });
    expect(lastChallenge, 201, null, `mfa_challenge_${index + 1}_allowed`);
    if (index === 9) {
      assert.equal(lastChallenge.headers.get("x-ratelimit-limit"), "10", "the MFA limit header");
      assert.equal(lastChallenge.headers.get("x-ratelimit-remaining"), "0", "the MFA window is exhausted");
    }
  }
  rateLimited(
    await request("POST", "/v1/account/mfa/challenges", {
      session: mfaSession,
      body: { factor: "totp" },
    }),
    "mfa_challenge_eleventh_refused",
  );

  const mfaLoginB = await login(projectB, "abuse-mfa-b@example.com", password, "198.51.100.41");
  expect(mfaLoginB, 201, null, "mfa_user_signed_in_on_another_project");
  expect(
    await request("POST", "/v1/account/mfa/challenges", {
      project: projectB,
      session: sessionFrom(mfaLoginB),
      body: { factor: "totp" },
    }),
    201,
    null,
    "same_user_id_has_its_own_project_quota",
  );

  // A different account on the same project and IP is not blocked by the first
  // account's user limit.
  await createUser(projectA, "abuse-mfa-other", "abuse-mfa-other@example.com");
  const other = await login(projectA, "abuse-mfa-other@example.com", password, "198.51.100.42");
  expect(other, 201, null, "second_mfa_user_signed_in");
  expect(
    await request("POST", "/v1/account/mfa/challenges", {
      session: sessionFrom(other),
      body: { factor: "totp" },
    }),
    201,
    null,
    "mfa_limit_is_per_user",
  );

  // ---- GraphQL's per-IP minute window ------------------------------------

  const graphqlIp = "198.51.100.50";
  let graphqlResponse = null;
  for (let index = 0; index < 60; index += 1) {
    graphqlResponse = await request("POST", "/v1/graphql", {
      ip: graphqlIp,
      body: { query: "{ __typename }" },
    });
    assert.notEqual(graphqlResponse.status, 429, `graphql request ${index + 1} stays within the minute`);
  }
  rateLimited(
    await request("POST", "/v1/graphql", { ip: graphqlIp, body: { query: "{ __typename }" } }),
    "graphql_sixty_first_refused",
    60,
  );
  const trustedGraphql = await request("POST", "/v1/graphql", {
    key: keys[projectA],
    ip: graphqlIp,
    body: { query: "{ __typename }" },
  });
  assert.notEqual(trustedGraphql.status, 429, "a project key is trusted with GraphQL throughput");
  passed("graphql_key_trusted");

  process.stdout.write(
    JSON.stringify({ suite: "abuse-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}