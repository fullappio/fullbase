// Console redirect and email-template proof.
//
// This deployment has no short-link store: the console redirects are the fixed
// route table the reference registers under
// `src/Appwrite/Platform/Modules/Console/Http/Redirects/`, so there is no code
// generation, collision or expiry to prove. The proof covers:
//   - every redirect route, its console path, and the request query re-encoded
//     the way `http_build_query` does
//   - the console host fail-closed (404 instead of a redirect loop) and the
//     non-GET 404
//   - the `_APP_CONSOLE_URL` allow-list: a non-HTTP scheme is a 500, and an
//     attacker-controlled path or query always stays on the console origin
//   - the reference `X-Frame-Options`, `X-XSS-Protection` and `X-UA-Compatible`
//     web headers
//   - all nine console email templates, the default and requested locale, the
//     exact parameter errors, public access, and the built-in default that
//     ignores project template overrides
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/console-redirects-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-console-redirects-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node console-redirects-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const consoleUrl = "https://console.example.test";
const consoleHost = new URL(consoleUrl).host;
const foreignProject = "console-redirects-foreign";
const templates = [
  "verification",
  "magicSession",
  "recovery",
  "invitation",
  "mfaChallenge",
  "sessionAlert",
  "otpSession",
  "otpVerification",
  "otpRecovery",
];
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "console-redirects-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};

function boot(configuredConsoleUrl, state) {
  rmSync(state, { recursive: true, force: true });
  return new Miniflare(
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
      resourcePersistencePath: resolve(state),
      queueProducers: { EVENTS: "console-redirects-events" },
      queueConsumers: { "console-redirects-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        APP_STORAGE_ANTIVIRUS: "disabled",
        _APP_OPENSSL_KEY_V1: "synthetic-console-redirects-proof-instance-key",
        _APP_OPENSSL_KEY_CURRENT: "1",
        _APP_OPTIONS_FORCE_HTTPS: "disabled",
        _APP_OPTIONS_ABUSE: "disabled",
        _APP_CONSOLE_URL: configuredConsoleUrl,
      },
    }),
  );
}

function request(runtime, path, options = {}) {
  const { host = "127.0.0.1", method = "GET", headers = {} } = options;
  const url = path.startsWith("http") ? path : `http://${host}${path}`;
  return runtime
    .dispatchFetch(url, { method, headers, redirect: "manual" })
    .then(async (response) => {
      const text = await response.text();
      let json = null;
      try {
        json = text ? JSON.parse(text) : null;
      } catch {
        json = null;
      }
      return { status: response.status, headers: response.headers, location: response.headers.get("location"), text, json };
    });
}

function expect(response, status, label) {
  assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
  passed(label);
  return response;
}

function expectRedirect(response, target, label) {
  assert.equal(response.status, 302, `${label}: expected 302, got ${response.status}: ${response.text}`);
  assert.equal(response.location, target, `${label}: expected Location ${target}, got ${response.location}`);
  passed(label);
  return response;
}

async function template(runtime, templateId, { locale, project = "console" } = {}) {
  const query = locale === undefined ? "" : `?locale=${encodeURIComponent(locale)}`;
  return request(runtime, `/v1/console/templates/email/${templateId}${query}`, {
    headers: { "x-appwrite-project": project },
  });
}

const validState = `${dataDirectory}-valid`;
const invalidState = `${dataDirectory}-invalid`;
const runtime = boot(consoleUrl, validState);
const invalid = boot("javascript:alert(1)", invalidState);

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();
  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
    foreignProject,
  );
  // A project-level custom template must never leak into the console default.
  await exec(
    "UPDATE platform_projects SET project_metadata=? WHERE id='console'",
    JSON.stringify({
      smtp: { enabled: true },
      templates: {
        "email.recovery-en": {
          subject: "Custom subject",
          message: "Custom message",
          senderName: "Custom Sender",
          senderEmail: "custom@example.test",
        },
      },
    }),
  );
  await migrate(await invalid.getD1Database("PLATFORM"), migrations);

  // ---- redirects ----------------------------------------------------------

  expectRedirect(await request(runtime, "/"), `${consoleUrl}/`, "root_redirects_to_console");
  expectRedirect(
    await request(runtime, "/login?redirect=%2Fconsole&space=a+b"),
    `${consoleUrl}/sign-in?redirect=%2Fconsole&space=a+b`,
    "login_redirects_to_sign_in",
  );
  expectRedirect(
    await request(runtime, "/register/team?plan=pro"),
    `${consoleUrl}/sign-up?plan=pro`,
    "register_path_redirects_to_sign_up",
  );
  expectRedirect(await request(runtime, "/auth/confirm?token=t"), `${consoleUrl}/auth/confirm?token=t`, "auth_path_is_preserved");
  expectRedirect(
    await request(runtime, "/invite?teamId=team&membershipId=membership"),
    `${consoleUrl}/join?teamId=team&membershipId=membership`,
    "invite_redirects_to_join",
  );
  expectRedirect(await request(runtime, "/mfa?redirect=%2Fconsole"), `${consoleUrl}/mfa?redirect=%2Fconsole`, "mfa_path_is_preserved");

  expectRedirect(await request(runtime, "/recover"), `${consoleUrl}/recovery`, "recover_without_credentials_opens_recovery");
  expectRedirect(
    await request(runtime, "/recover?userId=user&secret=secret"),
    `${consoleUrl}/reset?userId=user&secret=secret`,
    "recover_with_credentials_opens_reset",
  );
  expectRedirect(
    await request(runtime, "/recover?userId=user"),
    `${consoleUrl}/recovery?userId=user`,
    "recover_without_secret_opens_recovery",
  );
  expectRedirect(
    await request(runtime, "/recover?userId=0&secret=secret"),
    `${consoleUrl}/recovery?userId=0&secret=secret`,
    "recover_treats_zero_credential_as_missing",
  );

  const headed = expectRedirect(await request(runtime, "/login"), `${consoleUrl}/sign-in`, "web_headers_are_set");
  assert.equal(headed.headers.get("x-frame-options"), "SAMEORIGIN", "X-Frame-Options");
  assert.equal(headed.headers.get("x-ua-compatible"), "IE=Edge", "X-UA-Compatible");
  assert.equal(
    headed.headers.get("x-xss-protection"),
    "1; mode=block; report=/v1/xss?url=%2Flogin",
    "X-XSS-Protection carries the encoded request URI",
  );

  // On the console's own host the proxy serves these paths; redirecting would loop.
  // These paths are not `/v1` routes, so the reference answers their 404 with
  // its HTML error view (app/controllers/general.php:1574-1592).
  const consoleHostLogin = expect(await request(runtime, "/login", { host: consoleHost }), 404, "console_host_is_not_redirected");
  assert.equal(consoleHostLogin.headers.get("content-type"), "text/html; charset=UTF-8", "console host 404 page");
  assert.ok(consoleHostLogin.text.includes("<span class='type'>general_route_not_found</span>"), "console host 404 type");
  expect(await request(runtime, "/", { host: consoleHost }), 404, "console_host_root_is_not_redirected");

  const nonGet = expect(await request(runtime, "/login", { method: "POST" }), 404, "non_get_redirect_path_is_not_found");
  assert.ok(nonGet.text.includes("<span class='type'>general_route_not_found</span>"), "non-GET 404 type");
  expect(await request(runtime, "/sign-in"), 404, "unknown_console_path_is_not_found");

  // A query value is copied, never resolved as a new origin.
  for (const [path, label] of [
    ["/login?next=https%3A%2F%2Fevil.example%2Fsteal", "absolute_url_query_keeps_the_console_host"],
    ["/login?next=%2F%2Fevil.example%2Fsteal", "scheme_relative_query_keeps_the_console_host"],
  ]) {
    const response = await request(runtime, path);
    assert.equal(response.status, 302, `${label}: expected 302, got ${response.status}: ${response.text}`);
    assert.equal(new URL(response.location).host, consoleHost, `${label}: the query cannot change the target host`);
    passed(label);
  }

  const pathEscape = expect(await request(runtime, "/auth//evil.example/steal"), 302, "absolute_path_keeps_the_console_host");
  assert.equal(new URL(pathEscape.location).host, consoleHost, "the request path cannot leave the console origin");

  const invalidTarget = expect(await request(invalid, "/login"), 500, "invalid_console_scheme_is_a_server_error");
  // `/login` is not a `/v1` route: the reference renders its HTML error view,
  // with the generic "Server Error" message of a 500 (general.php:1505-1526).
  assert.ok(invalidTarget.text.includes("<span class='type'>general_server_error</span>"), "invalid console URL 500 type");
  assert.ok(invalidTarget.text.includes("<h1>Server Error</h1>"), "invalid console URL 500 message");

  // ---- email templates ----------------------------------------------------

  const recovery = expect(await template(runtime, "recovery"), 200, "recovery_template_is_public");
  assert.deepEqual(
    Object.keys(recovery.json).sort(),
    ["locale", "message", "replyToEmail", "replyToName", "senderEmail", "senderName", "subject", "templateId"],
    "the response model is exactly the reference EmailTemplate",
  );
  assert.equal(recovery.json.templateId, "recovery");
  assert.equal(recovery.json.locale, "en");
  assert.equal(recovery.json.subject, "Password Reset for {{project}}");
  assert.ok(recovery.json.message.includes("{{redirect}}"), "the preview keeps the unresolved link placeholder");
  assert.ok(recovery.json.message.includes("Hello {{user}},"), "known placeholders are replaced");
  assert.ok(recovery.json.message.includes("Reset password"), "the button text is rendered");
  for (const field of ["senderName", "senderEmail", "replyToEmail", "replyToName"]) {
    assert.equal(recovery.json[field], "", `${field} is empty on the built-in default`);
  }

  const french = expect(await template(runtime, "recovery", { locale: "fr" }), 200, "template_accepts_a_requested_locale");
  assert.equal(french.json.locale, "fr", "the requested locale is echoed");
  assert.equal(french.json.subject, "Réinitialisation du mot de passe", "the localized subject is used");

  const emptyLocale = expect(await template(runtime, "recovery", { locale: "" }), 200, "an_empty_locale_uses_the_fallback");
  assert.equal(emptyLocale.json.locale, "en", "the fallback locale is _APP_LOCALE");

  for (const templateId of templates) {
    const response = await template(runtime, templateId);
    assert.equal(response.status, 200, `${templateId}: expected 200, got ${response.status}: ${response.text}`);
    assert.equal(response.json.templateId, templateId, `${templateId}: templateId`);
    assert.ok(response.json.subject.length > 0, `${templateId}: subject is not empty`);
    assert.ok(response.json.message.length > 0, `${templateId}: message is not empty`);
  }
  passed("template_covers_every_type");

  const magic = await template(runtime, "magicSession");
  assert.ok(!magic.json.message.includes("{{securityPhrase}}"), "magicSession blanks the security phrase");
  const otp = await template(runtime, "otpSession");
  assert.ok(!otp.json.message.includes("{{securityPhrase}}"), "otpSession fills the security phrase");
  passed("template_special_placeholders_match_the_reference");

  const unknownTemplate = expect(await template(runtime, "invalidTemplate"), 400, "template_rejects_an_unknown_id");
  assert.equal(unknownTemplate.json?.type, "general_argument_invalid", "unknown template type");
  assert.equal(
    unknownTemplate.json?.message,
    "Invalid `templateId` param: Value must be one of (verification, magicSession, recovery, invitation, mfaChallenge, sessionAlert, otpSession, otpVerification, otpRecovery)",
    "unknown template message",
  );

  const unknownLocale = expect(await template(runtime, "recovery", { locale: "not-a-locale" }), 400, "template_rejects_an_unknown_locale");
  assert.equal(unknownLocale.json?.type, "general_argument_invalid", "unknown locale type");
  assert.match(
    unknownLocale.json?.message ?? "",
    /^Invalid `locale` param: Value must be one of \(/,
    "unknown locale message lists the locale codes",
  );
  assert.ok(unknownLocale.json.message.includes("fr"), "the locale list names fr");

  const mixedCase = expect(await template(runtime, "recovery", { locale: "FR" }), 400, "template_locale_is_case_sensitive");
  assert.equal(mixedCase.json?.type, "general_argument_invalid", "mixed-case locale type");

  const overridden = await template(runtime, "recovery");
  assert.notEqual(overridden.json.subject, "Custom subject", "the console default ignores the project template override");
  assert.equal(overridden.json.senderEmail, "", "the console default ignores the project sender");
  passed("template_ignores_project_template_overrides");

  const foreign = expect(
    await template(runtime, "recovery", { project: foreignProject }),
    200,
    "template_supports_any_project_header",
  );
  assert.equal(foreign.json.subject, recovery.json.subject, "the console template acts on the console project only");

  expect(await request(runtime, "/v1/console/templates/email/"), 404, "template_without_an_id_is_not_found");
  expect(await request(runtime, "/v1/console/templates/email/recovery/en"), 404, "template_with_extra_segments_is_not_found");

  process.stdout.write(
    JSON.stringify({ suite: "console-redirects-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await Promise.allSettled([runtime.dispose(), invalid.dispose()]);
  rmSync(validState, { recursive: true, force: true });
  rmSync(invalidState, { recursive: true, force: true });
}