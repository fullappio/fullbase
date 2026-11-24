// Usage: node crates/fullboard/migration/fixtures/users-alerts-unsubscribed-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database and imports the
// `alertsUnsubscribed` variants through the real `users-sql` importer:
// monitor ids, `type:<type>` entries, an empty array, and an absent field.
// The same export is replayed to prove the upsert is idempotent; a second
// export replaces the array; malformed shapes are refused before any SQL.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node users-alerts-unsubscribed-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

const run = (text) => execFileSync(importer, ["users-sql"], { input: text }).toString();
const row = (id) =>
  db.prepare("SELECT * FROM platform_users WHERE project_id='console' AND id=?").get(id);

const first = readFileSync(resolve(here, "users-alerts-unsubscribed.jsonl"));
db.exec(run(first));

// 1. The array is preserved exactly, including `type:<type>` entries.
assert.deepEqual(JSON.parse(row("alerts-user-a").alerts_unsubscribed), [
  "type:usage",
  "monitor-1",
  "type:http",
]);
assert.equal(
  db.prepare("SELECT json_type(alerts_unsubscribed) AS kind FROM platform_users WHERE id='alerts-user-a'").get().kind,
  "array",
);
pass("monitor and type entries are preserved");

// 2. The empty array is an explicit opt-in-free value, and an absent field uses
//    the reference default (an empty array).
assert.deepEqual(JSON.parse(row("alerts-user-empty").alerts_unsubscribed), []);
assert.deepEqual(JSON.parse(row("alerts-user-absent").alerts_unsubscribed), []);
pass("empty and absent arrays become []");

// 3. Replaying the same export is idempotent: rows and arrays are unchanged.
const snapshot = () =>
  db.prepare("SELECT id,alerts_unsubscribed FROM platform_users ORDER BY id").all()
    .map((entry) => [entry.id, entry.alerts_unsubscribed]);
const before = snapshot();
db.exec(run(first));
assert.deepEqual(snapshot(), before);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_users").get().total, 3);
pass("re-import is idempotent");

// 4. A later export replaces the whole array instead of merging it.
const replaced = {
  projectId: "console",
  user: {
    $id: "alerts-user-a",
    $createdAt: "2026-04-01T00:00:00.000+00:00",
    $updatedAt: "2026-04-02T00:00:00.000+00:00",
    registration: "2026-04-01T00:00:00.000+00:00",
    accessedAt: "2026-04-02T00:00:00.000+00:00",
    email: "alerts-user-a@example.com",
    emailVerification: true,
    status: true,
    name: "Alerts User A",
    impersonator: false,
    mfa: false,
    prefs: {},
    phone: "",
    phoneVerification: false,
    alertsUnsubscribed: ["type:usage"],
  },
};
db.exec(run(JSON.stringify(replaced)));
assert.deepEqual(JSON.parse(row("alerts-user-a").alerts_unsubscribed), ["type:usage"]);
const replacedState = snapshot();
db.exec(run(JSON.stringify(replaced)));
assert.deepEqual(snapshot(), replacedState);
pass("re-import replaces the array idempotently");

// 5. Malformed shapes are refused before any SQL is emitted.
const base = {
  projectId: "console",
  user: {
    $id: "alerts-user-invalid",
    $createdAt: "2026-04-01T00:00:00.000+00:00",
    status: true,
    prefs: {},
    alertsUnsubscribed: "type:usage",
  },
};
for (const [value, message] of [
  ["type:usage", /alertsUnsubscribed must be a string array/],
  [["type:usage", 7], /alertsUnsubscribed\[1\] must be a non-empty string/],
  [[""], /alertsUnsubscribed\[0\] must be a non-empty string/],
]) {
  const result = spawnSync(importer, ["users-sql"], {
    input: JSON.stringify({ ...base, user: { ...base.user, alertsUnsubscribed: value } }),
  });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr.toString(), message);
  assert.equal(row("alerts-user-invalid"), undefined);
}
pass("malformed arrays are refused");

console.log(`users-alerts-unsubscribed-proof: ${passed.length} scenarios passed`);