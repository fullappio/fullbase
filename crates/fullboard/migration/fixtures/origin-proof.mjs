// Origin and CORS parity proof.
//
// Drives the Worker bundle with Miniflare and exercises `worker/src/origin.rs`
// through `worker/src/cors.rs`: project platforms (web, Android, Apple, Flutter,
// React Native), custom schemes, the callback scheme, loopback aliases, console
// and admin origins, proxy rules, wildcard subdomains, scheme/host/port
// normalisation, Unicode/punycode hosts and malformed authorities.
//
// Usage:
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   node crates/fullboard/migration/fixtures/origin-proof.mjs \
//     crates/fullboard/worker/build /tmp/opencode/fullboard-origin-proof-state
//
// The proof applies every D1 migration to the persistence directory, seeds two
// projects, their platforms and proxy rules, then asserts the exact
// `Access-Control-Allow-Origin` echo or its absence. It needs no session and no
// external service: it drives the public `GET /v1/health/version`, plus one
// request carrying a seeded standard key to prove the key path.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node origin-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");

const project = "origin-proof";
const otherProject = "origin-proof-other";
const trustedProject = "origin-proof-trusted";
const key = "standard_synthetic_origin_proof";
const stamp = "2026-03-01T00:00:00.000+00:00";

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
    queueProducers: { EVENTS: "origin-proof-events" },
    queueConsumers: { "origin-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_DOMAIN: "api.example.test",
      _APP_CONSOLE_DOMAIN: "localhost",
      _APP_CONSOLE_URL: "https://console.example.test",
      _APP_CONSOLE_SCHEMA: "exp,custom.origin",
      _APP_CONSOLE_TRUSTED_PROJECTS: trustedProject,
    },
  }),
);

// Miniflare's D1 `exec()` takes one statement at a time; migrations contain
// triggers whose bodies span lines, so split on top-level `;` instead.
function splitStatements(sql) {
  const statements = [];
  let lines = [];
  let trigger = false;
  const flush = () => {
    const statement = lines.join("\n").trim();
    const code = statement
      .split(/\r?\n/)
      .filter((line) => {
        const value = line.trim();
        return value !== "" && !value.startsWith("--");
      })
      .join("\n");
    if (code !== "") {
      statements.push(statement);
    }
    lines = [];
    trigger = false;
  };
  for (const line of sql.split(/\r?\n/)) {
    const trimmed = line.trim();
    lines.push(line);
    if (trimmed === "" || trimmed.startsWith("--")) {
      continue;
    }
    if (!trigger) {
      const firstLine = lines.find((candidate) => {
        const value = candidate.trim();
        return value !== "" && !value.startsWith("--");
      });
      trigger = /^CREATE\s+(?:TEMP\s+|TEMPORARY\s+)?TRIGGER\b/i.test(firstLine ?? "");
    }
    if (trigger) {
      if (/^END;\s*$/i.test(line)) {
        flush();
      }
      continue;
    }
    if (trimmed.endsWith(";")) {
      flush();
    }
  }
  flush();
  return statements;
}

function platform(id, type, { hostname = "", key = "" } = {}) {
  return JSON.stringify({
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    type,
    hostname,
    key,
    fingerprints: [],
  });
}

const scenario = [];
const passed = (name) => {
  scenario.push(name);
  console.log("ok", name);
};

const keyDigest = createHash("sha256").update(key).digest("hex");

try {
  const db = await runtime.getD1Database("PLATFORM");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    for (const [index, sql] of splitStatements(readFileSync(resolve(migrations, file), "utf8")).entries()) {
      try {
        await db.prepare(sql).run();
      } catch (error) {
        throw new Error(`migration ${file} statement ${index + 1} failed: ${error}\n${sql.slice(0, 400)}`);
      }
    }
  }

  const statement = (sql, ...values) => db.prepare(sql).bind(...values);
  await db.batch([
    statement("INSERT INTO platform_projects(id) VALUES(?)", project),
    statement("INSERT INTO platform_projects(id) VALUES(?)", otherProject),
    statement("INSERT INTO platform_projects(id) VALUES(?)", trustedProject),
    statement(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      project,
      keyDigest,
      JSON.stringify(["locale.read"]),
    ),
    // Project platforms: the trigger folds web hostnames and native keys into platform_hosts.
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-web",
      platform("platform-web", "web", { hostname: "browser.example.com" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-wildcard",
      platform("platform-wildcard", "web", { hostname: "*.apps.example.com" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-flutter-web",
      platform("platform-flutter-web", "flutter-web", { hostname: "flutter.example.com" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-mixed",
      platform("platform-mixed", "web", { hostname: "Mixed.Example.COM" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-android",
      platform("platform-android", "android", { key: "com.example.android" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-apple",
      platform("platform-apple", "apple", { key: "com.example.ios" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-react-native",
      platform("platform-react-native", "react-native-ios", { key: "com.example.reactnative" }),
    ),
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      project,
      "platform-scheme",
      platform("platform-scheme", "scheme", { key: "platform.origin" }),
    ),
    // The other project's platform must never unlock the target project.
    statement(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      otherProject,
      "platform-other-web",
      platform("platform-other-web", "web", { hostname: "other.example.com" }),
    ),
    // Proxy rules: the target's own rule, the other project's rule, and one owned by a trusted project.
    statement(
      "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document) VALUES(?,?,?,1,?)",
      project,
      "rule-proxy",
      "proxy.example.com",
      JSON.stringify({ $id: "rule-proxy", domain: "proxy.example.com", status: "verified", type: "api" }),
    ),
    statement(
      "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document) VALUES(?,?,?,1,?)",
      otherProject,
      "rule-other-proxy",
      "other-proxy.example.net",
      JSON.stringify({
        $id: "rule-other-proxy",
        domain: "other-proxy.example.net",
        status: "verified",
        type: "api",
      }),
    ),
    statement(
      "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document) VALUES(?,?,?,1,?)",
      trustedProject,
      "rule-trusted-proxy",
      "trusted-proxy.example.net",
      JSON.stringify({
        $id: "rule-trusted-proxy",
        domain: "trusted-proxy.example.net",
        status: "verified",
        type: "api",
      }),
    ),
  ]);

  const hosts = await statement("SELECT platform_hosts FROM platform_projects WHERE id=?").bind(project).first();
  assert.deepEqual(JSON.parse(hosts.platform_hosts).sort(), [
    "*.apps.example.com",
    "browser.example.com",
    "com.example.android",
    "com.example.ios",
    "com.example.reactnative",
    "flutter.example.com",
    "mixed.example.com",
  ]);
  passed("platform_hosts_fold_platforms");

  async function fetchOrigin(origin, { method = "GET", headers = {}, omitOrigin = false } = {}) {
    const merged = { "x-appwrite-project": project, ...headers };
    if (!omitOrigin) {
      merged.origin = origin;
    }
    const response = await runtime.dispatchFetch("http://api.example.test/v1/health/version", {
      method,
      headers: merged,
      redirect: "manual",
    });
    const text = await response.text();
    const kind = response.headers.get("content-type") || "";
    const body = text && kind.split(";")[0].trim() === "application/json" ? JSON.parse(text) : null;
    return { response, status: response.status, headers: response.headers, body };
  }

  async function expectOrigin(
    name,
    origin,
    { status = 200, header, method = "GET", headers = {}, omitOrigin = false } = {},
  ) {
    const result = await fetchOrigin(origin, { method, headers, omitOrigin });
    const expected =
      header === undefined
        ? (status === 200 || status === "allowed") && typeof origin === "string"
          ? origin.toLowerCase()
          : null
        : header;
    if (status === "allowed") {
      assert.notEqual(result.status, 403, `${name}: origin was refused (${JSON.stringify(result.body)})`);
    } else {
      assert.equal(result.status, status, `${name}: expected ${status}, got ${result.status} ${JSON.stringify(result.body)}`);
    }
    assert.equal(
      result.headers.get("access-control-allow-origin"),
      expected,
      `${name}: Access-Control-Allow-Origin`,
    );
    if (status === 403) {
      assert.equal(result.body?.type, "general_unknown_origin", `${name}: denial type`);
    }
    passed(name);
    return result;
  }

  // 1. Registered web platforms, by host only.
  await expectOrigin("web_registered", "https://browser.example.com");
  await expectOrigin("web_host_case_normalised", "https://Browser.Example.COM", {
    header: "https://browser.example.com",
  });
  await expectOrigin("web_custom_port_is_echoed", "https://browser.example.com:8443", {
    header: "https://browser.example.com:8443",
  });
  await expectOrigin("web_default_port_is_not_dropped", "https://browser.example.com:443", {
    header: "https://browser.example.com:443",
  });
  await expectOrigin("web_path_is_ignored_for_matching", "https://browser.example.com/reset?next=1#ok", {
    header: "https://browser.example.com/reset?next=1#ok",
  });
  await expectOrigin("web_platform_host_is_folded_lowercase", "https://mixed.example.com");
  await expectOrigin("flutter_web_platform", "https://flutter.example.com");
  await expectOrigin("tauri_uses_registered_hosts", "tauri://localhost", { header: "tauri://localhost" });
  await expectOrigin("capacitor_uses_registered_hosts", "capacitor://browser.example.com", {
    header: "capacitor://browser.example.com",
  });
  await expectOrigin("chrome_extension_uses_registered_hosts", "chrome-extension://browser.example.com", {
    header: "chrome-extension://browser.example.com",
  });

  // 2. Wildcard subdomains, exact reference semantics: any depth, never the root.
  await expectOrigin("wildcard_subdomain", "https://pr-42.apps.example.com");
  await expectOrigin("wildcard_root_denied", "https://apps.example.com", { status: 403 });

  // 3. Deployment hosts: API, console URL, console domain.
  await expectOrigin("api_host", "https://api.example.test");
  await expectOrigin("console_url_host", "https://console.example.test");
  await expectOrigin("console_domain_host", "http://localhost:5173", { header: "http://localhost:5173" });

  // 4. Loopback aliases follow the allow list exactly.
  await expectOrigin("loopback_v4", "http://127.0.0.1:5173", { header: "http://127.0.0.1:5173" });
  await expectOrigin("loopback_v6", "http://[::1]:5173", { header: "http://[::1]:5173" });
  await expectOrigin("loopback_lookalike_denied", "http://127.0.0.1.example.com", { status: 403 });
  await expectOrigin("loopback_other_denied", "http://127.0.0.2", { status: 403 });
  await expectOrigin("loopback_trailing_dot_denied", "http://localhost.", { status: 403 });

  // 5. Project proxy rules, and only for their own project.
  await expectOrigin("proxy_rule_allows_own_project", "https://proxy.example.com");
  await expectOrigin("proxy_rule_other_project_denied", "https://other-proxy.example.net", { status: 403 });
  await expectOrigin("unregistered_origin_denied", "https://evil.example.com", { status: 403 });
  await expectOrigin("cross_project_platform_denied", "https://other.example.com", { status: 403 });

  // 6. Custom schemes: callback, console schema, registered platform scheme, native platforms.
  await expectOrigin("callback_scheme", "appwrite-callback-origin-proof://", { header: null });
  await expectOrigin("console_schema", "custom.origin://app", { header: null });
  await expectOrigin("platform_scheme", "platform.origin://app", { header: null });
  await expectOrigin("android_scheme", "appwrite-android://com.example.android", {
    header: "appwrite-android://com.example.android",
  });
  await expectOrigin("apple_scheme", "appwrite-ios://com.example.ios", {
    header: "appwrite-ios://com.example.ios",
  });
  await expectOrigin("react_native_scheme", "appwrite-macos://com.example.reactnative", {
    header: "appwrite-macos://com.example.reactnative",
  });
  await expectOrigin("exp_scheme", "exp://index", { header: null });
  await expectOrigin("unknown_scheme_denied", "random-scheme://localhost", {
    status: 403,
    header: "random-scheme://localhost",
  });
  await expectOrigin("callback_for_other_project_denied", "appwrite-callback-origin-proof-other://", {
    status: 403,
  });

  // 7. Malformed authorities: never reflected, never accepted.
  await expectOrigin("userinfo_denied", "https://user:pass@browser.example.com", { status: 403 });
  await expectOrigin("userinfo_after_host_denied", "https://browser.example.com@evil.example.com", {
    status: 403,
  });
  await expectOrigin("backslash_denied", "https://browser.example.com\\evil.example.com", { status: 403 });
  await expectOrigin("trailing_dot_denied", "https://browser.example.com.", { status: 403 });
  await expectOrigin("empty_port_denied", "https://browser.example.com:", { status: 403 });
  await expectOrigin("ambiguous_port_denied", "https://browser.example.com:80:90", { status: 403 });
  await expectOrigin("oversized_port_denied", "https://browser.example.com:65536", { status: 403 });
  await expectOrigin("non_numeric_port_denied", "https://browser.example.com:https", { status: 403 });
  await expectOrigin("comma_joined_origin_denied", "https://evil.example,pr-42.apps.example.com", { status: 403 });
  await expectOrigin("opaque_origin_denied", "null", { status: 403 });

  // 8. Unicode and punycode: the reference compares host strings as they are, with no IDNA step.
  await expectOrigin("unicode_host_denied", "https://bücher.example.com", { status: 403 });
  await expectOrigin("punycode_host_denied", "https://xn--bcher-kva.example.com", { status: 403 });

  // 9. Scheme case is not normalised, exactly like parse_url() in the reference.
  await expectOrigin("uppercase_scheme_denied", "HTTPS://browser.example.com", {
    status: 403,
    header: "https://browser.example.com",
  });
  await expectOrigin("uppercase_custom_scheme_denied", "APPWRITE-ANDROID://com.example.android", {
    status: 403,
    header: "appwrite-android://com.example.android",
  });

  // 10. Admin mode: only console/deployment hosts, never project platforms or untrusted proxy rules.
  await expectOrigin("admin_console_url_allowed", "https://console.example.test", {
    status: "allowed",
    headers: { "x-appwrite-mode": "admin" },
  });
  await expectOrigin("admin_console_domain_allowed", "http://localhost:3000", {
    status: "allowed",
    headers: { "x-appwrite-mode": "admin" },
    header: "http://localhost:3000",
  });
  await expectOrigin("admin_project_platform_denied", "https://browser.example.com", {
    status: 403,
    headers: { "x-appwrite-mode": "admin" },
  });
  await expectOrigin("admin_own_proxy_rule_denied", "https://proxy.example.com", {
    status: 403,
    headers: { "x-appwrite-mode": "admin" },
  });
  await expectOrigin("admin_trusted_proxy_rule_allowed", "https://trusted-proxy.example.net", {
    status: "allowed",
    headers: { "x-appwrite-mode": "admin" },
  });

  // 11. A valid API key skips the CSRF origin refusal but must still not be reflected.
  await expectOrigin("key_allows_request_without_reflection", "https://evil.example.com", {
    headers: { "x-appwrite-key": key },
    header: null,
  });
  await expectOrigin("junk_key_does_not_bypass_origin", "https://evil.example.com", {
    status: 403,
    headers: { "x-appwrite-key": "standard_junk_key" },
  });

  // 12. Preflight: a syntactically valid origin is echoed, a malformed one never is.
  await expectOrigin("preflight_valid_unregistered", "https://Unregistered.INVALID", {
    method: "OPTIONS",
    status: 204,
    header: "https://unregistered.invalid",
  });
  await expectOrigin("preflight_userinfo_denied", "https://user@browser.example.com", {
    method: "OPTIONS",
    status: 204,
  });
  await expectOrigin("preflight_backslash_denied", "https://browser.example.com\\evil", {
    method: "OPTIONS",
    status: 204,
  });
  await expectOrigin("preflight_trailing_dot_denied", "https://browser.example.com.", {
    method: "OPTIONS",
    status: 204,
  });
  await expectOrigin("preflight_empty_port_denied", "https://browser.example.com:", {
    method: "OPTIONS",
    status: 204,
  });
  await expectOrigin("preflight_oversized_port_denied", "https://browser.example.com:99999", {
    method: "OPTIONS",
    status: 204,
  });
  await expectOrigin("preflight_opaque_origin", "null", { method: "OPTIONS", status: 204 });
  await expectOrigin("preflight_without_origin", null, {
    method: "OPTIONS",
    status: 204,
    omitOrigin: true,
  });

  console.log(`\n${scenario.length} origin scenarios passed`);
} finally {
  await runtime.dispose();
}