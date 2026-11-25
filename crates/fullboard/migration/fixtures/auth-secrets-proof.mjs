// At-rest secret envelope proof (P-06).
//
// Usage: node crates/fullboard/migration/fixtures/auth-secrets-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database and checks:
//
//   * the `auth_secrets` envelope: AES-256-GCM with a fresh nonce, associated
//     data bound to [project, user, purpose, record], key versions and rotation;
//   * refusal of a wrong project, field, purpose or key, of a tampered value,
//     of a placeholder instance key and of `sealed:unavailable`;
//   * the `0141` inventory and the `project-secrets-sql` backfill over the
//     fixture: clear SMTP/LDAP passwords become sealed siblings, the clear slot
//     disappears, `sealed:unavailable` is preserved and a second run is a no-op;
//   * a plaintext scan of every text column of every table for the synthetic
//     SMTP, LDAP, transfer, project-key, provider, OAuth2 and VCS credentials;
//   * backward compatibility: a row sealed with V1 still opens after
//     `_APP_OPENSSL_KEY_CURRENT` moves to 2, and the backfill reseals it;
//   * the database guards: the `$updatedAt`-guarded UPDATE, the sealed-slot
//     shape trigger and the late-write inventory.
//
// The Node envelope here is the same format the worker writes
// (`crates/utopia/auth/src/secrets.rs`): SHA-256 over
// "appwrite cloudflare auth storage v1\0" + the instance key, AES-256-GCM, a
// 12-byte nonce and JSON-encoded associated data
// ["<project>","<user>","<purpose>","<record>"].
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createCipheriv, createDecipheriv, createHash, randomBytes } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node auth-secrets-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");

const KEY_V1 = "synthetic-auth-secrets-proof-key-v1";
const KEY_V2 = "synthetic-auth-secrets-proof-key-v2";
const PLACEHOLDER_KEY = "your-secret-key";
const KEYS = { 1: KEY_V1, 2: KEY_V2 };

const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  // `0139_project_scoped_ids.sql` drops `platform_registered_hosts` before it
  // renames `platform_client_registrations`. SQLite reparses the three
  // client-registration triggers during the rename and fails on the missing
  // view. The file recreates the triggers at the end, so dropping them first is
  // the step it is missing; no migration file is edited here.
  if (file === "0139_project_scoped_ids.sql") {
    db.exec(
      "DROP TRIGGER IF EXISTS platform_client_registration_inserted;" +
        "DROP TRIGGER IF EXISTS platform_client_registration_updated;" +
        "DROP TRIGGER IF EXISTS platform_client_registration_deleted;",
    );
  }
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}
assert.ok(
  db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='platform_project_secret_backfill'").get(),
  "0141 applied its backfill ledger",
);
assert.ok(
  db.prepare("SELECT 1 FROM sqlite_master WHERE type='view' AND name='platform_project_plaintext_secrets'").get(),
  "0141 applied its plaintext view",
);

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

// ---------------------------------------------------------------------------
// The envelope, independently implemented
// ---------------------------------------------------------------------------

function derive(key) {
  return createHash("sha256")
    .update(Buffer.concat([Buffer.from("appwrite cloudflare auth storage v1\0"), Buffer.from(key)]))
    .digest();
}

function associatedData(project, user, purpose, record) {
  return Buffer.from(JSON.stringify([project, user, purpose, record]));
}

function seal({ project, record, value, key = KEY_V1, version = 1, purpose = "project-metadata", user = "" }) {
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", derive(key), nonce);
  cipher.setAAD(associatedData(project, user, purpose, record));
  const data = Buffer.concat([cipher.update(value, "utf8"), cipher.final(), cipher.getAuthTag()]);
  return JSON.stringify({ version, nonce: nonce.toString("base64"), data: data.toString("base64") });
}

function open({ project, record, sealed, key = KEY_V1, purpose = "project-metadata", user = "" }) {
  try {
    const envelope = JSON.parse(sealed);
    const nonce = Buffer.from(envelope.nonce, "base64");
    const data = Buffer.from(envelope.data, "base64");
    const decipher = createDecipheriv("aes-256-gcm", derive(key), nonce, { authTagLength: 16 });
    decipher.setAAD(associatedData(project, user, purpose, record));
    decipher.setAuthTag(data.subarray(data.length - 16));
    return Buffer.concat([decipher.update(data.subarray(0, data.length - 16)), decipher.final()]).toString("utf8");
  } catch {
    return null;
  }
}

function metadata(project) {
  const row = db.prepare("SELECT project_metadata FROM platform_projects WHERE id=?").get(project);
  return row ? JSON.parse(row.project_metadata) : null;
}

const env = (overrides = {}) => ({
  ...process.env,
  _APP_OPENSSL_KEY_V1: KEY_V1,
  _APP_OPENSSL_KEY_CURRENT: "1",
  ...overrides,
});

const backfill = (input, overrides = {}) =>
  spawnSync(importer, ["project-secrets-sql"], { input, env: env(overrides), encoding: "utf8" });

const backfillFile = (file, overrides = {}) =>
  backfill(readFileSync(resolve(here, file), "utf8"), overrides);

function inventory() {
  return db
    .prepare("SELECT project_id, field FROM platform_project_secret_backfill ORDER BY project_id, field")
    .all()
    .map((row) => `${row.project_id}:${row.field}`);
}

function plaintextView() {
  return db
    .prepare("SELECT project_id, field FROM platform_project_plaintext_secrets ORDER BY project_id, field")
    .all()
    .map((row) => `${row.project_id}:${row.field}`);
}

// 1. The envelope round-trips and names its key version.
{
  const sealed = seal({ project: "parity-secrets-a", record: "smtp.password", value: "clear-smtp-a" });
  assert.equal(JSON.parse(sealed).version, 1);
  assert.equal(open({ project: "parity-secrets-a", record: "smtp.password", sealed }), "clear-smtp-a");
  assert.notEqual(
    seal({ project: "parity-secrets-a", record: "smtp.password", value: "same" }),
    seal({ project: "parity-secrets-a", record: "smtp.password", value: "same" }),
    "a fresh nonce per value",
  );
  pass("envelope-round-trip");
}

// 2. A value cannot move to another project, field or purpose, or use another key.
{
  const sealed = seal({ project: "parity-secrets-a", record: "smtp.password", value: "bound" });
  assert.equal(open({ project: "parity-secrets-b", record: "smtp.password", sealed }), null);
  assert.equal(open({ project: "parity-secrets-a", record: "ldap.bindPassword", sealed }), null);
  assert.equal(open({ project: "parity-secrets-a", record: "smtp.password", sealed, purpose: "project-transfer" }), null);
  assert.equal(open({ project: "parity-secrets-a", record: "smtp.password", sealed, key: KEY_V2 }), null);
  const tampered = JSON.parse(sealed);
  tampered.data = Buffer.from("tampered").toString("base64");
  assert.equal(
    open({ project: "parity-secrets-a", record: "smtp.password", sealed: JSON.stringify(tampered) }),
    null,
  );
  pass("envelope-refuses-wrong-binding");
}

// 3. Rotation: V1 stays readable, V2 only opens the resealed value.
{
  const first = seal({ project: "parity-rotate", record: "smtp.password", value: "rotate-me", key: KEY_V1 });
  const second = seal({
    project: "parity-rotate",
    record: "smtp.password",
    value: open({ project: "parity-rotate", record: "smtp.password", sealed: first, key: KEY_V1 }),
    key: KEY_V2,
    version: 2,
  });
  assert.equal(JSON.parse(second).version, 2);
  assert.equal(open({ project: "parity-rotate", record: "smtp.password", sealed: second, key: KEY_V2 }), "rotate-me");
  assert.equal(open({ project: "parity-rotate", record: "smtp.password", sealed: second, key: KEY_V1 }), null);
  pass("envelope-rotation");
}

// 4. A placeholder instance key is refused before any SQL is printed.
{
  const record = JSON.stringify({ id: "parity-secrets-a", project_metadata: JSON.stringify({ smtp: { password: "x" } }) });
  const result = backfill(`${record}\n`, {
    _APP_OPENSSL_KEY_V1: PLACEHOLDER_KEY,
  });
  assert.notEqual(result.status, 0, "the placeholder key must fail");
  assert.equal(result.stdout, "", "no SQL for a placeholder key");
  assert.match(result.stderr, /_APP_OPENSSL_KEY_V1/);
  const missing = backfill(`${record}\n`, {
    _APP_OPENSSL_KEY_V1: "",
  });
  assert.notEqual(missing.status, 0, "a missing key must fail");
  assert.equal(missing.stdout, "");
  pass("placeholder-key-rejected");
}

// ---------------------------------------------------------------------------
// Seed the fixture rows, then check the inventory
// ---------------------------------------------------------------------------

const insertProject = db.prepare("INSERT INTO platform_projects(id, project_metadata) VALUES(?, ?)");
for (const line of readFileSync(resolve(here, "project-secrets.jsonl"), "utf8").split("\n")) {
  if (!line.trim()) continue;
  const record = JSON.parse(line);
  const id = record.id ?? record.projectId;
  const raw = record.project_metadata ?? JSON.stringify(record.metadata);
  insertProject.run(id, raw);
}

const expectedInventory = [
  "parity-secrets-a:ldap.bindPassword",
  "parity-secrets-a:smtp.password",
  "parity-secrets-c:smtp.password",
  "parity-secrets-e:smtp.password",
];
assert.deepEqual(inventory(), expectedInventory);
assert.deepEqual(plaintextView(), expectedInventory);
assert.equal(
  db.prepare("SELECT count(*) AS total FROM platform_project_secret_backfill WHERE project_id='parity-secrets-b'").get()
    .total,
  0,
  "sealed:unavailable is not a clear secret",
);
pass("migration-inventory");

// ---------------------------------------------------------------------------
// Backfill the fixture
// ---------------------------------------------------------------------------

const beforeD = metadata("parity-secrets-d");
const sql = backfillFile("project-secrets.jsonl");
assert.equal(sql.status, 0, sql.stderr);
const statement = sql.stdout;
assert.equal((statement.match(/UPDATE platform_projects/g) ?? []).length, 4, "a, b, c and e change; d does not");
assert.equal(statement.includes("clear-smtp-a"), false, "the clear SMTP password stays out of the SQL file");
assert.equal(statement.includes("clear-ldap-a"), false, "the clear LDAP password stays out of the SQL file");
assert.equal(statement.includes("quo'te-pass"), false, "a quoted clear password stays out of the SQL file");
assert.equal(statement.includes("wrapped-pass"), false, "a wrapped clear password stays out of the SQL file");
assert.equal(statement.includes("json_extract(project_metadata,'$.$updatedAt')"), true, "updates are guarded");
assert.match(statement, /-- parity-secrets-e: sealed smtp\.password \(unguarded: no \$updatedAt stamp\)/);
db.exec(statement);

const a = metadata("parity-secrets-a");
assert.equal(a.smtp.password, undefined, "a: no clear slot");
assert.equal(a.smtp.host, "smtp.example.com", "a: other settings are preserved");
assert.equal(a.smtp.port, 587);
assert.equal(a.smtp.senderEmail, "no-reply@example.com");
assert.equal(a.$createdAt, "2026-05-01T00:00:00.000+00:00");
assert.equal(
  open({ project: "parity-secrets-a", record: "smtp.password", sealed: a.smtp.sealedPassword }),
  "clear-smtp-a",
);
assert.equal(a.ldap.bindPassword, undefined, "a: no clear LDAP slot");
assert.equal(a.ldap.bindDn, "cn=admin,dc=example,dc=org");
assert.equal(
  open({ project: "parity-secrets-a", record: "ldap.bindPassword", sealed: a.ldap.sealedBindPassword }),
  "clear-ldap-a",
);
assert.equal(a.smtp.sealedPassword, a.smtp.sealedPassword.trim(), "the envelope is a JSON string");

const b = metadata("parity-secrets-b");
assert.equal(b.smtp.password, undefined);
assert.equal(b.smtp.sealedPassword, "sealed:unavailable", "b: the SMTP placeholder is preserved");
assert.equal(b.ldap.bindPassword, undefined);
assert.equal(b.ldap.sealedBindPassword, "sealed:unavailable", "b: the LDAP placeholder is preserved");

const c = metadata("parity-secrets-c");
assert.equal(c.smtp.password, undefined);
assert.equal(open({ project: "parity-secrets-c", record: "smtp.password", sealed: c.smtp.sealedPassword }), "quo'te-pass");
assert.equal(c.smtp.host, "smtp.example.net");

assert.deepEqual(metadata("parity-secrets-d"), beforeD, "d: a project without a secret is untouched");
assert.equal(
  open({ project: "parity-secrets-e", record: "smtp.password", sealed: metadata("parity-secrets-e").smtp.sealedPassword }),
  "wrapped-pass",
  "e: the wrapped object form is sealed too",
);
pass("backfill-seals-clear-passwords");

assert.deepEqual(inventory(), [], "the ledger is empty after the backfill");
assert.deepEqual(plaintextView(), [], "the plaintext view is empty after the backfill");

const stored = ["parity-secrets-a", "parity-secrets-b", "parity-secrets-c", "parity-secrets-d", "parity-secrets-e"]
  .map((id) => JSON.stringify({ id, project_metadata: JSON.stringify(metadata(id)) }))
  .join("\n");
const again = backfill(`${stored}\n`);
assert.equal(again.status, 0, again.stderr);
assert.equal(again.stdout.trim(), "", "a second run over the stored rows is a no-op");
pass("backfill-idempotent");

// ---------------------------------------------------------------------------
// Every other sealed credential stays ciphertext at rest
// ---------------------------------------------------------------------------

const project = "parity-secrets-a";
const keySecret = "synthetic-project-key-secret";
const transferSecret = "synthetic-transfer-secret";
const providerSecret = "synthetic-provider-credential";
const oauthSecret = "synthetic-oauth2-client-secret";
const vcsSecret = "synthetic-vcs-installation-token";

db.prepare(
  "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, profile, sealed_secret) VALUES(?,?,?,?,?,?)",
).run(
  project,
  "proof-key",
  createHash("sha256").update(keySecret).digest("hex"),
  JSON.stringify(["users.read"]),
  "{}",
  seal({ project, record: "proof-key", value: keySecret, purpose: "project-api-key" }),
);
db.prepare(
  "INSERT INTO platform_project_transfers(id, project_id, sender_team_id, sender_team_sequence, secret, sealed_secret, expires_at, expires_at_ms, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
).run(
  "proof-transfer",
  project,
  "proof-team",
  "1",
  null,
  seal({ project: "console", record: "proof-transfer", value: transferSecret, purpose: "project-transfer" }),
  "2026-06-01T00:00:00.000+00:00",
  1_780_000_000_000,
  "2026-05-01T00:00:00.000+00:00",
  "2026-05-01T00:00:00.000+00:00",
);
db.prepare(
  "INSERT INTO platform_messaging_provider_catalog(project_id, id, sequence, provider, name, created_at, updated_at, channel, enabled, options, sealed_credentials) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
).run(
  project,
  "proof-provider",
  1,
  "smtp",
  "Proof SMTP",
  "2026-05-01T00:00:00.000+00:00",
  "2026-05-01T00:00:00.000+00:00",
  "email",
  1,
  "{}",
  seal({ project, record: "proof-provider", value: providerSecret, purpose: "messaging-provider" }),
);
db.prepare("INSERT INTO platform_project_oauth2(project_id, project_sequence, sealed_settings) VALUES(?,?,?)").run(
  project,
  "7",
  seal({ project, record: "7", value: JSON.stringify({ google: { clientSecret: oauthSecret } }), purpose: "project-oauth2" }),
);
db.prepare(
  "INSERT INTO platform_vcs_installations(project_id, id, provider, provider_installation_id, access_token, refresh_token, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?)",
).run(
  project,
  "proof-installation",
  "github",
  "42",
  seal({ project, record: "proof-installation", value: vcsSecret, purpose: "vcs-installation" }),
  "",
  "2026-05-01T00:00:00.000+00:00",
  "2026-05-01T00:00:00.000+00:00",
);

const storedKey = db.prepare("SELECT sealed_secret FROM platform_project_keys WHERE id='proof-key'").get().sealed_secret;
assert.equal(open({ project, record: "proof-key", sealed: storedKey, purpose: "project-api-key" }), keySecret);
assert.equal(open({ project: "other", record: "proof-key", sealed: storedKey, purpose: "project-api-key" }), null);
const storedTransfer = db.prepare("SELECT sealed_secret FROM platform_project_transfers WHERE id='proof-transfer'").get()
  .sealed_secret;
assert.equal(
  open({ project: "console", record: "proof-transfer", sealed: storedTransfer, purpose: "project-transfer" }),
  transferSecret,
);
const storedProvider = db
  .prepare("SELECT sealed_credentials FROM platform_messaging_provider_catalog WHERE id='proof-provider'")
  .get().sealed_credentials;
assert.equal(
  open({ project, record: "proof-provider", sealed: storedProvider, purpose: "messaging-provider" }),
  providerSecret,
);
const storedOauth = db.prepare("SELECT sealed_settings FROM platform_project_oauth2 WHERE project_id=?").get(project)
  .sealed_settings;
assert.match(
  open({ project, record: "7", sealed: storedOauth, purpose: "project-oauth2" }),
  new RegExp(oauthSecret),
);
const storedVcs = db
  .prepare("SELECT access_token FROM platform_vcs_installations WHERE id='proof-installation'")
  .get().access_token;
assert.equal(open({ project, record: "proof-installation", sealed: storedVcs, purpose: "vcs-installation" }), vcsSecret);
assert.equal(
  open({ project, record: "proof-installation", sealed: storedVcs, purpose: "vcs-installation", key: KEY_V2 }),
  null,
);
pass("stored-credentials-open-with-their-binding");

function textColumns() {
  const tables = db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
    .all();
  const columns = [];
  for (const { name } of tables) {
    for (const column of db.prepare(`PRAGMA table_info("${name}")`).all()) {
      if ((column.type || "").toUpperCase() === "TEXT") columns.push([name, column.name]);
    }
  }
  return columns;
}

function plaintextHits(secrets) {
  const hits = [];
  for (const [table, column] of textColumns()) {
    const rows = db.prepare(`SELECT "${column}" AS value FROM "${table}" WHERE "${column}" IS NOT NULL`).all();
    for (const row of rows) {
      const value = String(row.value);
      for (const secret of secrets) if (value.includes(secret)) hits.push(`${table}.${column}`);
    }
  }
  return hits;
}

const secrets = [
  "clear-smtp-a",
  "clear-ldap-a",
  "quo'te-pass",
  "wrapped-pass",
  keySecret,
  transferSecret,
  providerSecret,
  oauthSecret,
  vcsSecret,
];
assert.deepEqual(plaintextHits(secrets), [], "no clear credential in any text column");
assert.equal(textColumns().length > 100, true, "the scan covers the whole schema");
pass("plaintext-scan");

// ---------------------------------------------------------------------------
// Key rotation over a stored row, and refusal of a row that does not open
// ---------------------------------------------------------------------------

insertProject.run(
  "parity-rotate",
  JSON.stringify({
    $updatedAt: "2026-05-05T00:00:00.000+00:00",
    smtp: {
      host: "smtp.example.io",
      sealedPassword: seal({ project: "parity-rotate", record: "smtp.password", value: "rotate-me", key: KEY_V1 }),
    },
  }),
);
const rotated = backfill(JSON.stringify({ id: "parity-rotate", project_metadata: JSON.stringify(metadata("parity-rotate")) }), {
  _APP_OPENSSL_KEY_CURRENT: "2",
  _APP_OPENSSL_KEY_V2: KEY_V2,
});
assert.equal(rotated.status, 0, rotated.stderr);
assert.equal((rotated.stdout.match(/UPDATE platform_projects/g) ?? []).length, 1);
assert.equal(rotated.stdout.includes("rotate-me"), false, "rotation never prints the clear value");
db.exec(rotated.stdout);
const rotatedRow = metadata("parity-rotate");
assert.equal(JSON.parse(rotatedRow.smtp.sealedPassword).version, 2, "the row now names key version 2");
assert.equal(
  open({ project: "parity-rotate", record: "smtp.password", sealed: rotatedRow.smtp.sealedPassword, key: KEY_V2 }),
  "rotate-me",
);
assert.equal(
  open({ project: "parity-rotate", record: "smtp.password", sealed: rotatedRow.smtp.sealedPassword, key: KEY_V1 }),
  null,
  "the old key no longer opens the resealed value",
);
const rotatedAgain = backfill(
  JSON.stringify({ id: "parity-rotate", project_metadata: JSON.stringify(rotatedRow) }),
  { _APP_OPENSSL_KEY_CURRENT: "2", _APP_OPENSSL_KEY_V2: KEY_V2 },
);
assert.equal(rotatedAgain.status, 0, rotatedAgain.stderr);
assert.equal(rotatedAgain.stdout.trim(), "", "a current-version row emits nothing");
pass("rotation-reseals-stored-rows");

// A row sealed for another project, or with a malformed envelope, is refused
// instead of being silently skipped or written back.
insertProject.run(
  "parity-wrong-aad",
  JSON.stringify({ ldap: { sealedBindPassword: seal({ project: "other", record: "ldap.bindPassword", value: "x" }) } }),
);
const wrong = backfill(
  JSON.stringify({ id: "parity-wrong-aad", project_metadata: JSON.stringify(metadata("parity-wrong-aad")) }),
);
assert.notEqual(wrong.status, 0, "a wrong associated-data binding fails the backfill");
assert.equal(wrong.stdout, "");
const bad = backfill(JSON.stringify({ id: "parity-bad", project_metadata: JSON.stringify({ smtp: { sealedPassword: "garbage" } }) }));
assert.notEqual(bad.status, 0, "a malformed envelope fails the backfill");
assert.equal(bad.stdout, "");
assert.equal(
  backfill('{"id":"parity-secrets-a","project_metadata":"{}"}\n').status,
  0,
  "an empty metadata row is a no-op",
);
const duplicate = backfill(
  `${JSON.stringify({ id: "parity-duplicate", project_metadata: JSON.stringify({ smtp: { password: "a" } }) })}\n` +
    `${JSON.stringify({ id: "parity-duplicate", project_metadata: JSON.stringify({ smtp: { password: "b" } }) })}\n`,
);
assert.notEqual(duplicate.status, 0, "a duplicate project ID fails the backfill");
assert.equal(duplicate.stdout, "");
pass("backfill-refuses-unreadable-rows");

// ---------------------------------------------------------------------------
// Database guards and late writes
// ---------------------------------------------------------------------------

assert.throws(
  () => insertProject.run("parity-shape", JSON.stringify({ smtp: { sealedPassword: "not-an-envelope" } })),
  /sealed envelope/,
  "the shape trigger refuses a non-envelope sealed slot",
);
insertProject.run("parity-shape-unavailable", JSON.stringify({ smtp: { sealedPassword: "sealed:unavailable" } }));
insertProject.run(
  "parity-shape-ok",
  JSON.stringify({
    smtp: { sealedPassword: seal({ project: "parity-shape-ok", record: "smtp.password", value: "ok" }) },
  }),
);
pass("sealed-slot-shape-guard");

db.prepare("UPDATE platform_projects SET project_metadata=json_set(project_metadata,'$.smtp.password','late-pass') WHERE id='parity-secrets-d'").run();
assert.equal(inventory().includes("parity-secrets-d:smtp.password"), true, "a late clear write is recorded");
assert.equal(plaintextView().includes("parity-secrets-d:smtp.password"), true);
const late = backfill(
  JSON.stringify({ id: "parity-secrets-d", project_metadata: JSON.stringify(metadata("parity-secrets-d")) }),
);
assert.equal(late.status, 0, late.stderr);
assert.equal(late.stdout.includes("late-pass"), false);
db.exec(late.stdout);
assert.equal(metadata("parity-secrets-d").smtp.password, undefined);
assert.equal(
  open({
    project: "parity-secrets-d",
    record: "smtp.password",
    sealed: metadata("parity-secrets-d").smtp.sealedPassword,
  }),
  "late-pass",
);
assert.deepEqual(inventory(), [], "the ledger clears when the late value is sealed");
assert.deepEqual(plaintextHits(["late-pass"]), []);
pass("late-write-sealed");

// `sealed:unavailable` never opens, and the sealed shape guard lets it through
// so an imported project can record the missing credential.
assert.equal(open({ project: "parity-secrets-b", record: "smtp.password", sealed: "sealed:unavailable" }), null);
const unavailable = backfill(
  JSON.stringify({
    id: "parity-secrets-b",
    project_metadata: JSON.stringify({ ldap: { sealedBindPassword: "sealed:unavailable" } }),
  }),
);
assert.equal(unavailable.status, 0, unavailable.stderr);
assert.equal(unavailable.stdout.trim(), "", "sealed:unavailable is preserved, not rewritten");
pass("sealed-unavailable");

console.log(`\n${passed.length} auth secret scenarios passed`);