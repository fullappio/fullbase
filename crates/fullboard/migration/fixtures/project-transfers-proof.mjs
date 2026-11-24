// Project-transfer import proof.
//
// Usage: node crates/fullboard/migration/fixtures/project-transfers-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database, imports the
// project-transfers JSONL fixture through the real `project-transfers-sql`
// command, and checks the row mapping, idempotent re-import, foreign-key
// rejection, plaintext refusal, sealed-envelope handling and the preservation
// of transfer claim state and timestamps.
//
// `platform_project_transfers` has no status column. A transfer is open while
// `recipient_team_id` is empty, directed when it names a recipient, and a
// claimed transfer is deleted, so the proof compares that derived state with
// the fixture's exported `status`.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createCipheriv } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node project-transfers-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
const migrationFiles = readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort();
for (const file of migrationFiles) {
  // `0139_project_scoped_ids.sql` drops `platform_registered_hosts` before
  // `ALTER TABLE platform_client_registrations RENAME`. SQLite reparses the
  // three client-registration triggers during the rename and fails on the
  // missing view. The file recreates those triggers at the end, so dropping
  // them first is the step it is missing; no migration file is edited here.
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
  db.prepare("SELECT 1 FROM sqlite_master WHERE type='view' AND name='platform_registered_hosts'").get(),
);
assert.equal(
  db.prepare(
    "SELECT count(*) AS total FROM sqlite_master WHERE type='trigger'" +
      " AND name LIKE 'platform_client_registration_%'",
  ).get().total,
  3,
);

const project = "parity-transfers";
const other = "parity-transfers-other";
const stamp = "2026-05-01T00:00:00.000+00:00";

db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(other);
for (const [team, sequence] of [
  ["sender-team", 41],
  ["recipient-team", 42],
  ["other-team", 51],
]) {
  db.prepare(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES('console',?,?,?,?,?)",
  ).run(team, team, stamp, stamp, sequence);
}

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

const importFile = (mode, file) =>
  execFileSync(importer, [mode], { input: readFileSync(resolve(here, file)) }).toString();
const importText = (mode, text, env) =>
  execFileSync(importer, [mode], { input: text, env: { ...process.env, ...env } }).toString();
const count = () => db.prepare("SELECT count(*) AS total FROM platform_project_transfers").get().total;
const row = (projectId, id) =>
  db.prepare("SELECT rowid, * FROM platform_project_transfers WHERE project_id=? AND id=?").get(projectId, id);
const status = (transfer) => (transfer.recipient_team_id === "" ? "open" : "directed");

// 1. A valid import maps every reference field it can store.
const sql = importFile("project-transfers-sql", "project-transfers.jsonl");
assert.match(sql, /INSERT INTO platform_project_transfers/);
assert.match(sql, /ON CONFLICT\(id\) DO UPDATE/);
db.exec(sql);
assert.equal(count(), 3);

const open = row(project, "transfer-open");
assert.equal(open.resource_type, "projects");
assert.equal(open.project_id, project);
assert.equal(open.sender_team_id, "sender-team");
assert.equal(open.sender_team_sequence, "41");
assert.equal(open.recipient_team_id, "");
assert.equal(open.recipient_team_sequence, "");
assert.equal(open.created_at, "2026-05-01T00:00:00.000+00:00");
assert.equal(open.updated_at, "2026-05-01T00:00:00.000+00:00");
assert.equal(open.expires_at, "2026-05-02T00:00:00.000+00:00");
assert.equal(open.expires_at_ms, Date.parse("2026-05-02T00:00:00.000+00:00"));
assert.deepEqual(JSON.parse(open.secret), {
  version: 1,
  nonce: "c2VhbGVkLW5vbmNl",
  data: "c2VhbGVkLXRyYW5zZmVyLW9wZW4=",
});
assert.equal(open.secret.includes("sealed-transfer-open"), false);

const directed = row(project, "transfer-directed");
assert.equal(directed.sender_team_sequence, "41");
assert.equal(directed.recipient_team_id, "recipient-team");
assert.equal(directed.recipient_team_sequence, "42");
assert.equal(directed.created_at, "2026-05-01T01:00:00.000+00:00");
assert.equal(directed.updated_at, "2026-05-01T02:00:00.000+00:00");
assert.equal(directed.expires_at_ms, Date.parse("2026-05-03T01:00:00.000+00:00"));

const expired = row(other, "transfer-expired");
assert.equal(expired.project_id, other);
assert.equal(expired.sender_team_sequence, "51");
assert.equal(expired.secret, "sealed:unavailable");
assert.equal(expired.expires_at, "2020-01-02T00:00:00.000+00:00");
assert.equal(expired.expires_at_ms, Date.parse("2020-01-02T00:00:00.000+00:00"));
pass("valid import maps project, teams, sealed secret and timestamps");

// 2. Claim state survives and agrees with the exported status.
assert.equal(status(open), "open");
assert.equal(status(directed), "directed");
assert.equal(status(expired), "open");
assert.ok(Date.parse(expired.expires_at) < Date.parse(open.created_at));
assert.deepEqual(
  db.prepare("SELECT id FROM platform_project_transfers ORDER BY rowid").all().map((entry) => entry.id),
  ["transfer-expired", "transfer-open", "transfer-directed"],
);
pass("open, directed and expired transfer state is preserved in a deterministic order");

// 3. Re-importing the same file converges, rowids included.
const before = db.prepare("SELECT rowid, * FROM platform_project_transfers ORDER BY rowid").all();
db.exec(sql);
assert.equal(count(), 3);
assert.deepEqual(db.prepare("SELECT rowid, * FROM platform_project_transfers ORDER BY rowid").all(), before);
pass("idempotent re-import keeps the same rows and rowids");

// 4. A changed document updates in place instead of inserting a duplicate.
const updated = importText("project-transfers-sql", JSON.stringify({
  projectId: project,
  transfer: {
    $id: "transfer-open",
    $createdAt: "2026-05-01T00:00:00.000+00:00",
    $updatedAt: "2026-05-01T03:00:00.000+00:00",
    resourceType: "projects",
    resourceId: project,
    senderType: "teams",
    senderId: "sender-team",
    senderInternalId: "41",
    recipientType: "teams",
    recipientId: "",
    recipientInternalId: "",
    secret: { version: 1, nonce: "c2VhbGVkLW5vbmNl", data: "c2VhbGVkLXRyYW5zZmVyLXJvdGF0ZWQ=" },
    expire: "2026-05-04T00:00:00.000+00:00",
    status: "open",
  },
}));
db.exec(updated);
assert.equal(count(), 3);
const reopened = row(project, "transfer-open");
assert.equal(reopened.rowid, open.rowid);
assert.equal(reopened.updated_at, "2026-05-01T03:00:00.000+00:00");
assert.equal(reopened.expires_at, "2026-05-04T00:00:00.000+00:00");
assert.equal(JSON.parse(reopened.secret).data, "c2VhbGVkLXRyYW5zZmVyLXJvdGF0ZWQ=");
pass("ON CONFLICT(id) updates the existing transfer in place");

// 5. A project foreign key rejects an unknown tenant.
const missingProject = importText("project-transfers-sql", JSON.stringify({
  projectId: "missing-project",
  transfer: {
    $id: "transfer-missing",
    $createdAt: stamp,
    senderId: "sender-team",
    senderInternalId: "41",
    recipientId: "",
    recipientInternalId: "",
    secret: "sealed:unavailable",
    expire: "2026-05-02T00:00:00.000+00:00",
  },
}));
assert.throws(() => db.exec(missingProject), /FOREIGN KEY/i);
assert.equal(count(), 3);
pass("foreign keys reject a transfer for an unknown project");

// 6. Plaintext bearer secrets are refused before any SQL is emitted.
const plaintext = spawnSync(importer, ["project-transfers-sql"], {
  input: JSON.stringify({
    projectId: project,
    transfer: {
      $id: "transfer-plaintext",
      $createdAt: stamp,
      senderId: "sender-team",
      senderInternalId: "41",
      recipientId: "",
      recipientInternalId: "",
      secret: "plaintext-transfer-secret",
      expire: "2026-05-02T00:00:00.000+00:00",
    },
  }),
});
assert.notEqual(plaintext.status, 0);
assert.equal(plaintext.stdout.toString(), "");
assert.match(plaintext.stderr.toString(), /plaintext/i);
assert.match(plaintext.stderr.toString(), /sealed:unavailable/);
assert.equal(row(project, "transfer-plaintext"), undefined);
pass("plaintext transfer secrets are refused");

// 7. A reference aes-128-gcm envelope is resealed with the current key.
const instanceKey = "synthetic-transfer-instance-key";
const legacy = (plain) => {
  const key = Buffer.alloc(16);
  Buffer.from(instanceKey).copy(key, 0, 0, 16);
  const iv = Buffer.from("000102030405060708090a0b", "hex");
  const cipher = createCipheriv("aes-128-gcm", key, iv);
  const data = Buffer.concat([cipher.update(plain), cipher.final()]);
  return {
    data: data.toString("base64"),
    method: "aes-128-gcm",
    iv: iv.toString("hex"),
    tag: cipher.getAuthTag().toString("hex"),
    version: "1",
  };
};
const resealed = importText("project-transfers-sql", JSON.stringify({
  projectId: project,
  transfer: {
    $id: "transfer-legacy",
    $createdAt: "2026-05-02T00:00:00.000+00:00",
    senderId: "sender-team",
    senderInternalId: "41",
    recipientId: "",
    recipientInternalId: "",
    secret: legacy("legacy-transfer-secret"),
    expire: "2026-05-03T00:00:00.000+00:00",
  },
}), { _APP_OPENSSL_KEY_V1: instanceKey, _APP_OPENSSL_KEY_CURRENT: "1" });
db.exec(resealed);
const legacyRow = row(project, "transfer-legacy");
const legacySecret = JSON.parse(legacyRow.secret);
assert.equal(legacySecret.version, 1);
assert.ok(legacySecret.nonce);
assert.ok(legacySecret.data);
assert.equal(legacyRow.secret.includes("legacy-transfer-secret"), false);
assert.notEqual(legacySecret.data, legacy("legacy-transfer-secret").data);
pass("reference envelopes are resealed, never stored as plaintext");

// 8. Recipient and status inconsistencies fail at generation time.
const mismatch = spawnSync(importer, ["project-transfers-sql"], {
  input: JSON.stringify({
    projectId: project,
    transfer: {
      $id: "transfer-mismatch",
      $createdAt: stamp,
      senderId: "sender-team",
      senderInternalId: "41",
      recipientId: "recipient-team",
      recipientInternalId: "",
      secret: "sealed:unavailable",
      expire: "2026-05-02T00:00:00.000+00:00",
    },
  }),
});
assert.notEqual(mismatch.status, 0);
assert.match(mismatch.stderr.toString(), /both be empty or both be set/);

const badStatus = spawnSync(importer, ["project-transfers-sql"], {
  input: JSON.stringify({
    projectId: project,
    transfer: {
      $id: "transfer-bad-status",
      $createdAt: stamp,
      senderId: "sender-team",
      senderInternalId: "41",
      recipientId: "",
      recipientInternalId: "",
      secret: "sealed:unavailable",
      expire: "2026-05-02T00:00:00.000+00:00",
      status: "directed",
    },
  }),
});
assert.notEqual(badStatus.status, 0);
assert.match(badStatus.stderr.toString(), /status does not match/);
assert.equal(row(project, "transfer-mismatch"), undefined);
assert.equal(row(project, "transfer-bad-status"), undefined);
pass("recipient and status inconsistencies are rejected");

console.log(`project-transfers-proof: ${passed.length} scenarios passed`);