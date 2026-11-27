// Database transaction lifecycle proof.
//
// Exercises the surface the `/v1/{databases,tablesdb,documentsdb,vectorsdb}/transactions`
// routes own, against a real Worker on a migrated local D1:
//
//   create, read, list and delete of a transaction, the staged create / update / upsert /
//   delete / increment journal across two collections, operation ordering at commit, commit
//   through the body (a query-string commit is refused), the idempotent repeat of commit and
//   rollback, rollback discarding the journal, expiry answering 410 and the scheduled sweep
//   removing the expired transaction with everything it staged, a permission failure at
//   commit applying nothing, a manyToMany edge that names a record a later operation creates,
//   a dangling edge failing the commit with the reference relationship error, the
//   operation-count limit, project isolation, the deferred encryption contract (the journal
//   holds the envelope, the reader and the event hold the caller's plaintext), and the reference
//   shapes of staged answers (a staged upsert answers with the submitted data only, an operation
//   create without permissions has none pending, the bulk scope refusal and the TTL range text).
//
// Run after building the Worker and applying the migrations in a fresh local state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-transactions-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-transactions-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/database-transaction-lifecycle-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-transactions-state/v3
//
// The proof seeds two projects, a project key in each, one session user, seven collections and
// five records. It never talks to a second implementation: every assertion is the reference
// contract written down as an HTTP status, a D1 row, or an event payload.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node database-transaction-lifecycle-proof.mjs <worker bundle> <local D1 persistence>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "txn-lifecycle";
const other = "txn-lifecycle-isolated";
const key = "standard_synthetic_txn_lifecycle";
const otherKey = "standard_synthetic_txn_lifecycle_isolated";
const instanceKey = "synthetic-fullboard-transaction-lifecycle-key";
const user = "txn-owner";
const userSecret = "txn-owner-secret";
const session = Buffer.from(JSON.stringify({ id: user, secret: userSecret })).toString("base64");
const plaintext = "Deferred secret value that must never reach the transaction log";
const stamp = "2026-03-01T00:00:00.000+00:00";

const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "transaction-lifecycle:" + scenario, status: "passed" });

function options() {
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
    queueProducers: { EVENTS: "transaction-lifecycle-events" },
    queueConsumers: { "transaction-lifecycle-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: instanceKey,
    },
  });
}

function client(runtime) {
  return async function request(path, { method = "GET", projectId = project, secret = key, session: cookie, body } = {}) {
    const headers = { "x-appwrite-project": projectId };
    if (secret !== null) {
      headers["x-appwrite-key"] = secret;
    }
    if (cookie) {
      headers["x-appwrite-session"] = cookie;
    }
    const init = { method, headers };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    if (process.env.TXN_PROOF_TRACE) {
      console.error("[proof]", method, path.slice(0, 120));
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, init);
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
}

function collection(id, permissions, attributes) {
  return JSON.stringify({
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    $permissions: permissions,
    databaseId: "txn-db",
    name: id,
    description: "",
    enabled: true,
    documentSecurity: false,
    bytesMax: 65535,
    bytesUsed: 0,
    attributes: attributes.map((entry) => entry.definition),
    indexes: [],
  });
}

function attribute(key, definition, validation) {
  const base = { ...definition, key, status: "available", required: definition.required ?? false };
  return {
    key,
    definition: base,
    validation: validation ? { ...validation, key, status: "available" } : null,
  };
}

const tag = attribute("tag", { type: "string", size: 64, array: false, required: true });
const title = attribute("title", { type: "string", size: 256, array: false });
const counter = attribute(
  "count",
  { type: "integer", min: 0, max: 1000000, array: false, default: 0 },
  { type: "integer", min: 0, max: 1000000, array: false, default: 0, signed: true },
);
const note = attribute("note", {
  type: "string",
  size: 256,
  array: false,
  required: true,
  encrypt: true,
  filters: ["encrypt"],
});
const name = attribute("name", { type: "string", size: 64, array: false, required: true });
const label = attribute("label", { type: "string", size: 64, array: false, required: true });
const children = attribute("children", {
  type: "relationship",
  array: true,
  relatedCollection: "txn-children",
  relationType: "manyToMany",
  twoWay: true,
  twoWayKey: "parents",
  side: "parent",
  onDelete: "cascade",
});
const parents = attribute("parents", {
  type: "relationship",
  array: true,
  relatedCollection: "txn-parents",
  relationType: "manyToMany",
  twoWay: true,
  twoWayKey: "children",
  side: "child",
  onDelete: "cascade",
});

const collections = [
  ["txn-items", ["read(\"any\")", "create(\"any\")", "update(\"any\")", "delete(\"any\")"], [tag, title, counter]],
  ["txn-archive", ["read(\"any\")", "create(\"any\")", "update(\"any\")", "delete(\"any\")"], [tag]],
  ["txn-secured", ["create(\"users\")", "read(\"users\")", "update(\"users\")", "delete(\"users\")"], [tag, title]],
  ["txn-sealed", ["read(\"any\")", "create(\"any\")", "update(\"any\")"], [title, note]],
  ["txn-parents", ["read(\"any\")", "create(\"any\")", "update(\"any\")", "delete(\"any\")"], [name, children]],
  ["txn-children", ["read(\"any\")", "create(\"any\")", "update(\"any\")", "delete(\"any\")"], [label, parents]],
];

async function seed(db) {
  const statements = [
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(other),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, createHash("sha256").update(key).digest("hex"), JSON.stringify(["documents.read", "documents.write"])),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(
        other,
        createHash("sha256").update(otherKey).digest("hex"),
        JSON.stringify(["documents.read", "documents.write"]),
      ),
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}','{}')",
      )
      .bind(project, user),
    db
      .prepare(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) " +
          "VALUES(?,?,?,?,CAST(unixepoch('subsec')*1000 AS INTEGER),CAST(unixepoch('subsec')*1000 AS INTEGER)+86400000,1)",
      )
      .bind(project, user, user, createHash("sha256").update(userSecret).digest("hex")),
  ];
  for (const target of [project, other]) {
    statements.push(
      db
        .prepare("INSERT INTO platform_database_catalog(project_id,id,type,response) VALUES(?,?,?,?)")
        .bind(target, "txn-db", "legacy", JSON.stringify({ $id: "txn-db", name: "txn-db", enabled: true, type: "legacy" })),
    );
  }
  const install = (target, id, permissions, attributes) => {
    statements.push(
      db
        .prepare("INSERT INTO platform_collection_catalog(project_id,database_id,id,response) VALUES(?,?,?,?)")
        .bind(target, "txn-db", id, collection(id, permissions, attributes)),
    );
    attributes.forEach((entry, position) => {
      statements.push(
        db
          .prepare(
            "INSERT INTO platform_collection_schema(project_id,database_id,collection_id,kind,key,position,definition,detail,validation) " +
              "VALUES(?,?,?,'attribute',?,?,?,NULL,?)",
          )
          .bind(
            target,
            "txn-db",
            id,
            entry.key,
            position,
            JSON.stringify(entry.definition),
            entry.validation === null ? null : JSON.stringify(entry.validation),
          ),
      );
    });
  };
  for (const [id, permissions, attributes] of collections) {
    install(project, id, permissions, attributes);
  }
  // The isolated project shares the collection id so a cross-project request has a plausible
  // target; only its records differ.
  install(other, "txn-items", ["read(\"any\")"], [tag]);

  const records = [
    [project, "txn-items", "seed-a", { tag: "seed-a", count: 0, $permissions: ['read("any")'] }],
    [project, "txn-items", "seed-b", { tag: "seed-b", $permissions: ['read("any")'] }],
    [project, "txn-secured", "secured-seed", { tag: "secured-seed", title: "before", $permissions: [] }],
    [other, "txn-items", "foreign-only", { tag: "foreign-only", $permissions: ['read("any")'] }],
    [other, "txn-items", "seed-a", { tag: "isolated", count: 0, $permissions: ['read("any")'] }],
  ];
  for (const [target, collectionId, id, body] of records) {
    statements.push(
      db
        .prepare("INSERT INTO platform_data_records(project_id,database_id,collection_id,id,response) VALUES(?,?,?,?,?)")
        .bind(target, "txn-db", collectionId, id, JSON.stringify({ $id: id, $createdAt: stamp, $updatedAt: stamp, ...body })),
    );
  }
  await db.batch(statements);
}

async function count(db, sql, ...args) {
  const row = await db
    .prepare(sql)
    .bind(...args)
    .first();
  return Object.values(row ?? { n: 0 })[0];
}

const runtime = new Miniflare(options());
const db = await runtime.getD1Database("PLATFORM");
try {
  await seed(db);
  const request = client(runtime);

  // ---------------------------------------------------------------- create, read, list, delete

  const created = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(created.status, 201);
  assert.equal(created.body.status, "pending");
  assert.equal(created.body.operations, 0);
  const lifetime = new Date(created.body.expiresAt).getTime() - new Date(created.body.$createdAt).getTime();
  assert.ok(Math.abs(lifetime - 3600_000) < 2_000, "expiresAt is the creation time plus the TTL");
  const mixed = created.body.$id;

  const fetched = await request("/v1/databases/transactions/" + mixed);
  assert.equal(fetched.status, 200);
  assert.equal(fetched.body.status, "pending");
  assert.equal(fetched.body.$id, mixed);
  assert.equal(fetched.body.expiresAt, created.body.expiresAt);

  const listed = await request(
    "/v1/databases/transactions?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "equal", attribute: "status", values: ["pending"] })),
  );
  assert.equal(listed.status, 200);
  assert.ok(listed.body.transactions.some((transaction) => transaction.$id === mixed), "the open transaction is listed");

  const noTotal = await request("/v1/databases/transactions?total=false");
  assert.equal(noTotal.status, 200);
  assert.equal(noTotal.body.total, 0, "total=false skips the count");
  passed("create_read_list");

  // ------------------------------------------------------- staged writes stay inside the journal

  const staged = await request("/v1/databases/transactions/" + mixed + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-items",
          documentId: "mixed-new",
          data: { tag: "first", $permissions: ['read("any")'] },
        },
        { action: "update", databaseId: "txn-db", collectionId: "txn-items", documentId: "seed-a", data: { tag: "updated" } },
        {
          action: "increment",
          databaseId: "txn-db",
          collectionId: "txn-items",
          documentId: "seed-a",
          data: { attribute: "count", value: 2 },
        },
        {
          action: "upsert",
          databaseId: "txn-db",
          collectionId: "txn-archive",
          documentId: "mixed-upsert",
          data: { tag: "upserted", $permissions: ['read("any")'] },
        },
        { action: "delete", databaseId: "txn-db", collectionId: "txn-items", documentId: "seed-b" },
        {
          action: "update",
          databaseId: "txn-db",
          collectionId: "txn-items",
          documentId: "mixed-new",
          data: { tag: "second" },
        },
      ],
    },
  });
  assert.equal(staged.status, 201);
  assert.equal(staged.body.status, "pending");
  assert.equal(staged.body.operations, 6, "each staged operation counts once");
  assert.equal(staged.body.$id, mixed);

  const hidden = await request("/v1/databases/txn-db/collections/txn-items/documents/mixed-new");
  assert.equal(hidden.status, 404, "a staged create is invisible outside its transaction");
  const inside = await request(
    "/v1/databases/txn-db/collections/txn-items/documents/mixed-new?transactionId=" + mixed,
  );
  assert.equal(inside.status, 200);
  assert.equal(inside.body.tag, "second", "the pending view shows the last staged write");
  const insideList = await request("/v1/databases/txn-db/collections/txn-items/documents?transactionId=" + mixed);
  assert.equal(insideList.status, 200);
  assert.equal(insideList.body.total, 2, "the pending view lists the staged create beside the committed rows");
  const insideUpdate = await request(
    "/v1/databases/txn-db/collections/txn-items/documents/seed-a?transactionId=" + mixed,
  );
  assert.equal(insideUpdate.status, 200);
  assert.equal(insideUpdate.body.tag, "updated", "the pending view shows the staged update");
  assert.equal(insideUpdate.body.count, 2, "the pending view shows the staged increment");
  const insideDelete = await request(
    "/v1/databases/txn-db/collections/txn-items/documents/seed-b?transactionId=" + mixed,
  );
  assert.equal(insideDelete.status, 404, "the pending view hides a staged delete");

  const journal = await db
    .prepare(
      "SELECT position,action,record_id FROM platform_transaction_operations WHERE project_id=? AND transaction_id=? ORDER BY position",
    )
    .bind(project, mixed)
    .all();
  assert.equal(journal.results.length, 6, "the journal is persisted in D1");
  assert.deepEqual(
    journal.results.map((row) => row.action).sort(),
    ["create", "create", "delete", "update", "update", "update"],
  );
  passed("staged_operations_are_private");

  // ------------------------------------------------------------------ commit applies in order

  const eventsBefore = await count(db, "SELECT coalesce(max(id),0) AS n FROM platform_outbox WHERE project_id=?", project);
  // A PATCH param comes from the body only: the frozen `packages/http/src/Adapter/Swoole/Request.php`
  // (`generateInput`, lines 309-315) returns the payload for POST/PUT/PATCH/DELETE and never the query.
  // `?commit=true` alone therefore leaves both flags false and Transactions/Update.php refuses it.
  const queryCommit = await request("/v1/databases/transactions/" + mixed + "?commit=true", { method: "PATCH" });
  assert.equal(queryCommit.status, 400, "a query-string commit is not a commit");
  assert.equal(queryCommit.body.type, "general_bad_request");
  assert.equal(queryCommit.body.message, "Either commit or rollback must be true");
  const stillPending = await request("/v1/databases/transactions/" + mixed);
  assert.equal(stillPending.body.status, "pending", "the refused query-string commit applied nothing");
  const committed = await request("/v1/databases/transactions/" + mixed, { method: "PATCH", body: { commit: true } });
  assert.equal(committed.status, 200);
  assert.equal(committed.body.status, "committed");
  assert.equal(committed.body.operations, 6);

  const chained = await request("/v1/databases/txn-db/collections/txn-items/documents/mixed-new");
  assert.equal(chained.status, 200);
  assert.equal(chained.body.tag, "second", "the last staged update wins");
  const updated = await request("/v1/databases/txn-db/collections/txn-items/documents/seed-a");
  assert.equal(updated.status, 200);
  assert.equal(updated.body.tag, "updated");
  assert.equal(updated.body.count, 2, "the increment is applied after the update");
  assert.ok(updated.body.$createdAt, "an updated record keeps its creation date");
  const upserted = await request("/v1/databases/txn-db/collections/txn-archive/documents/mixed-upsert");
  assert.equal(upserted.status, 200);
  assert.equal(upserted.body.tag, "upserted");
  const deleted = await request("/v1/databases/txn-db/collections/txn-items/documents/seed-b");
  assert.equal(deleted.status, 404, "the staged delete is applied");

  const events = await db
    .prepare(
      "SELECT event,payload FROM platform_outbox WHERE project_id=? AND id>? ORDER BY id",
    )
    .bind(project, eventsBefore)
    .all();
  assert.equal(events.results.length, 6, "one event per staged operation");
  assert.deepEqual(
    events.results.map((row) => row.event.slice(row.event.lastIndexOf(".") + 1)),
    ["create", "update", "update", "update", "delete", "update"],
    "the events follow the journal order",
  );
  assert.equal(JSON.parse(events.results[5].payload).tag, "second", "the last event carries the final value");
  passed("commit_applies_in_order");

  // ------------------------------------------------------------ an idempotent repeat changes nothing

  const repeated = await request("/v1/databases/transactions/" + mixed, { method: "PATCH", body: { commit: true } });
  assert.equal(repeated.status, 400);
  assert.equal(repeated.body.type, "transaction_not_ready");
  const afterRepeat = await request("/v1/databases/txn-db/collections/txn-items/documents/mixed-new");
  assert.equal(afterRepeat.body.tag, "second", "a repeated commit applies nothing");
  assert.equal(afterRepeat.body.$updatedAt, chained.body.$updatedAt, "a repeated commit rewrites no record");
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_outbox WHERE project_id=? AND id>?", project, eventsBefore),
    6,
    "a repeated commit publishes no event",
  );
  const repeatedRollback = await request("/v1/databases/transactions/" + mixed, {
    method: "PATCH",
    body: { rollback: true },
  });
  assert.equal(repeatedRollback.status, 400);
  assert.equal(repeatedRollback.body.type, "transaction_not_ready", "a committed transaction cannot be rolled back");
  passed("idempotent_commit");

  // -------------------------------------------------------------------------- delete, then 404

  const removed = await request("/v1/databases/transactions/" + mixed, { method: "DELETE" });
  assert.equal(removed.status, 204);
  assert.equal((await request("/v1/databases/transactions/" + mixed)).status, 404);
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_operations WHERE project_id=? AND transaction_id=?", project, mixed),
    0,
    "deleting a transaction removes its journal",
  );
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_views WHERE project_id=? AND transaction_id=?", project, mixed),
    0,
    "deleting a transaction removes its staged view",
  );
  assert.equal((await request("/v1/databases/txn-db/collections/txn-items/documents/mixed-new")).status, 200, "committed records survive");
  passed("delete_removes_staged_objects");

  // ------------------------------------------------------------------------------ rollback

  const cancel = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(cancel.status, 201);
  const cancelled = cancel.body.$id;
  const cancelStage = await request("/v1/databases/transactions/" + cancelled + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-items",
          documentId: "rolled-back",
          data: { tag: "rolled-back" },
        },
      ],
    },
  });
  assert.equal(cancelStage.status, 201);
  const rolled = await request("/v1/databases/transactions/" + cancelled, { method: "PATCH", body: { rollback: true } });
  assert.equal(rolled.status, 200);
  assert.equal(rolled.body.status, "failed", "the reference marks a rollback failed");
  assert.equal(rolled.body.operations, 1);
  assert.equal((await request("/v1/databases/txn-db/collections/txn-items/documents/rolled-back")).status, 404);
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_operations WHERE project_id=? AND transaction_id=?", project, cancelled),
    0,
    "rollback discards the journal",
  );
  const repeatRollback = await request("/v1/databases/transactions/" + cancelled, { method: "PATCH", body: { rollback: true } });
  assert.equal(repeatRollback.status, 400);
  assert.equal(repeatRollback.body.type, "transaction_not_ready");
  const commitAfterRollback = await request("/v1/databases/transactions/" + cancelled, { method: "PATCH", body: { commit: true } });
  assert.equal(commitAfterRollback.status, 400);
  assert.equal(commitAfterRollback.body.type, "transaction_not_ready");
  passed("rollback_discards_and_is_idempotent");

  // ------------------------------------------------------------------------------- expiry

  const expiring = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 60 } });
  assert.equal(expiring.status, 201);
  const expired = expiring.body.$id;
  const expiredStage = await request("/v1/databases/transactions/" + expired + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-items",
          documentId: "expired-write",
          data: { tag: "expired-write" },
        },
      ],
    },
  });
  assert.equal(expiredStage.status, 201);
  await db
    .prepare("UPDATE platform_transactions SET expires_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)-5000 WHERE project_id=? AND id=?")
    .bind(project, expired)
    .run();

  const expiredCommit = await request("/v1/databases/transactions/" + expired, { method: "PATCH", body: { commit: true } });
  assert.equal(expiredCommit.status, 410);
  assert.equal(expiredCommit.body.type, "transaction_expired");
  const expiredStageAgain = await request("/v1/databases/transactions/" + expired + "/operations", {
    method: "POST",
    body: {
      operations: [
        { action: "delete", databaseId: "txn-db", collectionId: "txn-items", documentId: "seed-a" },
      ],
    },
  });
  assert.equal(expiredStageAgain.status, 410);
  assert.equal(expiredStageAgain.body.type, "transaction_expired");
  assert.equal((await request("/v1/databases/transactions/" + expired)).status, 200, "an expired transaction stays readable");
  assert.equal((await request("/v1/databases/txn-db/collections/txn-items/documents/expired-write")).status, 404);
  passed("expiry_rejects_commit_and_stage");

  // The scheduled sweep owns the removal; clear the task ledger so it runs now, and age the row
  // past the one-minute grace the sweep keeps for a commit that started at the boundary.
  await db.prepare("DELETE FROM platform_worker_jobs").run();
  await db
    .prepare("UPDATE platform_transactions SET expires_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)-120000 WHERE project_id=? AND id=?")
    .bind(project, expired)
    .run();
  const scheduled = await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  assert.equal(scheduled.outcome, "ok", "the scheduled handler runs");
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transactions WHERE project_id=? AND id=?", project, expired),
    0,
    "the sweep removes the expired transaction",
  );
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_operations WHERE project_id=? AND transaction_id=?", project, expired),
    0,
    "the sweep removes the staged journal",
  );
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_views WHERE project_id=? AND transaction_id=?", project, expired),
    0,
    "the sweep removes the staged view",
  );
  passed("scheduled_sweep_removes_expired");

  // ---------------------------------------------------------------- permission failure at commit

  const denied = await request("/v1/databases/transactions", { method: "POST", session, secret: null, body: { ttl: 3600 } });
  assert.equal(denied.status, 201, "a session user opens its own transaction");
  const secured = denied.body.$id;
  const securedStage = await request("/v1/databases/transactions/" + secured + "/operations", {
    method: "POST",
    session,
    secret: null,
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-secured",
          documentId: "secured-new",
          data: { tag: "secured-new", title: "created" },
        },
        {
          action: "update",
          databaseId: "txn-db",
          collectionId: "txn-secured",
          documentId: "secured-seed",
          data: { title: "changed" },
        },
      ],
    },
  });
  assert.equal(securedStage.status, 201);
  assert.equal(securedStage.body.operations, 2);
  // The collection loses every grant between staging and commit.
  await db
    .prepare("UPDATE platform_collection_catalog SET response=json_set(response,'$.\"$permissions\"',json('[]')) WHERE project_id=? AND id='txn-secured'")
    .bind(project)
    .run();
  const refused = await request("/v1/databases/transactions/" + secured, { method: "PATCH", session, secret: null, body: { commit: true } });
  assert.equal(refused.status, 401);
  assert.equal(refused.body.type, "user_unauthorized");
  assert.equal((await request("/v1/databases/txn-db/collections/txn-secured/documents/secured-new")).status, 404, "a refused commit writes nothing");
  const untouched = await request("/v1/databases/txn-db/collections/txn-secured/documents/secured-seed");
  assert.equal(untouched.status, 200);
  assert.equal(untouched.body.title, "before", "a refused commit applies no update");
  const failedRead = await request("/v1/databases/transactions/" + secured, { session, secret: null });
  assert.equal(failedRead.body.status, "failed");
  assert.equal(failedRead.body.operations, 2, "the journal of a refused commit is retained");
  const retryRefused = await request("/v1/databases/transactions/" + secured, {
    method: "PATCH",
    session,
    secret: null,
    body: { commit: true },
  });
  assert.equal(retryRefused.status, 400);
  assert.equal(retryRefused.body.type, "transaction_not_ready");
  passed("permission_failure_applies_nothing");

  // -------------------------------------------------------------------- operation count limit

  const limited = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(limited.status, 201);
  const bounded = limited.body.$id;
  const batch = (prefix, size) =>
    Array.from({ length: size }, (_, index) => ({
      action: "create",
      databaseId: "txn-db",
      collectionId: "txn-items",
      documentId: `${prefix}-${index}`,
      data: { tag: `${prefix}-${index}` },
    }));
  const first = await request("/v1/databases/transactions/" + bounded + "/operations", {
    method: "POST",
    body: { operations: batch("limit", 100) },
  });
  assert.equal(first.status, 201);
  assert.equal(first.body.operations, 100);
  const overflow = await request("/v1/databases/transactions/" + bounded + "/operations", {
    method: "POST",
    body: { operations: batch("overflow", 1) },
  });
  assert.equal(overflow.status, 400);
  assert.equal(overflow.body.type, "transaction_limit_exceeded");
  assert.match(overflow.body.message, /already has 100 operations, adding 1 would exceed the maximum of 100/);
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_transaction_operations WHERE project_id=? AND transaction_id=?", project, bounded),
    100,
    "the rejected batch adds no journal row",
  );
  passed("operation_limit");

  // ------------------------------------------------ a journal one D1 batch cannot replay

  // A staged journal whose replay would need more statements than one D1 batch can carry is
  // refused before anything is applied: the transaction turns terminal with the reference limit
  // error instead of failing the batch and staying pending forever. Seeding the journal directly
  // stands for a transaction staged before the guard, or one whose relation and delete statements
  // grew past the budget after staging.
  const oversized = "oversized-commit";
  const revision = (
    await db
      .prepare(
        "SELECT (coalesce(source_sequence,rowid)||':'||schema_revision) AS revision FROM platform_collection_catalog " +
          "WHERE project_id=? AND database_id='txn-db' AND id='txn-items'",
      )
      .bind(project)
      .first()
  ).revision;
  const positions = JSON.stringify(Array.from({ length: 300 }, (_, index) => index));
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_transactions(project_id,id,database_type,status,operations,created_at,updated_at,expires_at_ms) " +
          "VALUES(?,?,'legacy','pending',300,?3,?3,CAST(unixepoch('subsec')*1000 AS INTEGER)+3600000)",
      )
      .bind(project, oversized, stamp),
    db
      .prepare(
        "INSERT INTO platform_transaction_operations(project_id,transaction_id,position,operation_index,token,database_id," +
          "collection_id,record_id,database_type,schema_revision,action,payload) " +
          "SELECT ?,?,json_each.key+1,json_each.key+1,'seeded','txn-db','txn-items','oversize-'||(json_each.key+1),'legacy',?," +
          "'create',json_object('tag','oversize-'||(json_each.key+1)) FROM json_each(?)",
      )
      .bind(project, oversized, revision, positions),
  ]);
  const oversizedEvents = await count(db, "SELECT coalesce(max(id),0) AS n FROM platform_outbox WHERE project_id=?", project);
  const oversizedCommit = await request("/v1/databases/transactions/" + oversized, {
    method: "PATCH",
    body: { commit: true },
  });
  assert.equal(oversizedCommit.status, 400);
  assert.equal(oversizedCommit.body.type, "transaction_limit_exceeded");
  assert.match(oversizedCommit.body.message, /commit statements/);
  assert.equal(
    await count(
      db,
      "SELECT count(*) AS n FROM platform_data_records WHERE project_id=? AND collection_id='txn-items' AND id LIKE 'oversize-%'",
      project,
    ),
    0,
    "an oversize commit applies no record",
  );
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_outbox WHERE project_id=? AND id>?", project, oversizedEvents),
    0,
    "an oversize commit publishes no event",
  );
  const oversizedRead = await request("/v1/databases/transactions/" + oversized);
  assert.equal(oversizedRead.body.status, "failed", "the refused commit is terminal, not pending");
  assert.equal(oversizedRead.body.operations, 300, "the journal of the refused commit is retained");
  const oversizedRetry = await request("/v1/databases/transactions/" + oversized, {
    method: "PATCH",
    body: { commit: true },
  });
  assert.equal(oversizedRetry.status, 400);
  assert.equal(oversizedRetry.body.type, "transaction_not_ready", "the refused transaction is never retried as is");
  passed("oversize_commit_refused");

  // ------------------------------------------------------------------------- project isolation

  const foreign = await request("/v1/databases/transactions/" + bounded, {
    projectId: other,
    secret: otherKey,
  });
  assert.equal(foreign.status, 404, "a transaction is invisible to another project");
  const foreignCommit = await request("/v1/databases/transactions/" + bounded, {
    method: "PATCH",
    projectId: other,
    secret: otherKey,
    body: { commit: true },
  });
  assert.equal(foreignCommit.status, 404);
  const foreignStage = await request("/v1/databases/transactions/" + bounded + "/operations", {
    method: "POST",
    projectId: other,
    secret: otherKey,
    body: {
      operations: [
        { action: "create", databaseId: "txn-db", collectionId: "txn-items", documentId: "cross", data: { tag: "cross" } },
      ],
    },
  });
  assert.equal(foreignStage.status, 404);
  const foreignDelete = await request("/v1/databases/transactions/" + bounded, {
    method: "DELETE",
    projectId: other,
    secret: otherKey,
  });
  assert.equal(foreignDelete.status, 404);
  const crossTxn = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  const crossRecord = await request("/v1/databases/transactions/" + crossTxn.body.$id + "/operations", {
    method: "POST",
    body: {
      operations: [
        { action: "delete", databaseId: "txn-db", collectionId: "txn-items", documentId: "foreign-only" },
      ],
    },
  });
  assert.equal(crossRecord.status, 404, "a record of another project cannot be targeted");
  assert.equal(crossRecord.body.type, "document_not_found");
  const foreignRecord = await request("/v1/databases/txn-db/collections/txn-items/documents/seed-a", {
    projectId: other,
    secret: otherKey,
  });
  assert.equal(foreignRecord.status, 200);
  assert.equal(foreignRecord.body.tag, "isolated", "the isolated project keeps its own row");
  passed("project_isolation");

  // ------------------------------------------------------------------- deferred encryption

  const sealed = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(sealed.status, 201);
  const sealedTxn = sealed.body.$id;
  const sealedStage = await request("/v1/databases/transactions/" + sealedTxn + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-sealed",
          documentId: "sealed-new",
          data: { title: "sealed", note: plaintext, $permissions: ['read("any")'] },
        },
      ],
    },
  });
  assert.equal(sealedStage.status, 201);
  const sealedJournal = await db
    .prepare(
      "SELECT payload,preview_patch FROM platform_transaction_operations WHERE project_id=? AND transaction_id=?",
    )
    .bind(project, sealedTxn)
    .first();
  assert.match(sealedJournal.payload, /aes-128-gcm/, "the journal holds the envelope");
  assert.ok(!sealedJournal.payload.includes(plaintext), "the journal holds no plaintext");
  assert.ok(!(sealedJournal.preview_patch ?? "").includes(plaintext), "the pending patch holds no plaintext");
  // Every staged object of the transaction, not just the journal header.
  const sealedScan = await db
    .prepare(
      `SELECT
         (SELECT count(*) FROM platform_transaction_operations
          WHERE project_id=?1 AND transaction_id=?2 AND instr(payload,?3)>0) AS operations,
         (SELECT count(*) FROM platform_transaction_views
          WHERE project_id=?1 AND transaction_id=?2 AND instr(patch,?3)>0) AS views,
         (SELECT count(*) FROM platform_transaction_patches
          WHERE project_id=?1 AND transaction_id=?2 AND instr(patch,?3)>0) AS patches,
         (SELECT count(*) FROM platform_transaction_baselines
          WHERE project_id=?1 AND transaction_id=?2 AND instr(response,?3)>0) AS baselines`,
    )
    .bind(project, sealedTxn, plaintext)
    .first();
  assert.deepEqual(sealedScan, { operations: 0, views: 0, patches: 0, baselines: 0 }, "no staged object holds the plaintext");
  const plaintextRead = await request(
    "/v1/databases/txn-db/collections/txn-sealed/documents/sealed-new?transactionId=" + sealedTxn,
  );
  assert.equal(plaintextRead.status, 200);
  assert.equal(plaintextRead.body.note, plaintext, "the transaction reader still sees the caller's plaintext");
  const sealedEvents = await count(db, "SELECT coalesce(max(id),0) AS n FROM platform_outbox WHERE project_id=?", project);
  const sealedCommit = await request("/v1/databases/transactions/" + sealedTxn, { method: "PATCH", body: { commit: true } });
  assert.equal(sealedCommit.status, 200);
  const sealedRow = await db
    .prepare(
      "SELECT response FROM platform_data_records WHERE project_id=? AND database_id='txn-db' AND collection_id='txn-sealed' AND id='sealed-new'",
    )
    .bind(project)
    .first();
  assert.match(sealedRow.response, /aes-128-gcm/, "the committed row holds the envelope");
  assert.ok(!sealedRow.response.includes(plaintext));
  const sealedEvent = await db
    .prepare("SELECT payload FROM platform_outbox WHERE project_id=? AND id>? ORDER BY id LIMIT 1")
    .bind(project, sealedEvents)
    .first();
  assert.equal(JSON.parse(sealedEvent.payload).note, plaintext, "the committed event carries the plaintext");
  passed("deferred_encryption");

  // ------------------------------------------------------- relation edges after every record write

  // The edge table's foreign keys only accept rows that already exist. A manyToMany edge staged by
  // an earlier operation can therefore only name a record created by a later operation if the
  // commit writes every record before it writes any edge.
  const forward = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(forward.status, 201);
  const forwardTxn = forward.body.$id;
  const forwardStage = await request("/v1/databases/transactions/" + forwardTxn + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-parents",
          documentId: "forward-parent",
          data: { name: "forward-parent", children: ["forward-child"] },
        },
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-children",
          documentId: "forward-child",
          data: { label: "forward-child" },
        },
      ],
    },
  });
  assert.equal(forwardStage.status, 201);
  assert.equal((await request("/v1/databases/txn-db/collections/txn-children/documents/forward-child")).status, 404);
  const forwardCommit = await request("/v1/databases/transactions/" + forwardTxn, { method: "PATCH", body: { commit: true } });
  assert.equal(forwardCommit.status, 200);
  assert.equal(forwardCommit.body.status, "committed");
  assert.equal(
    (await request("/v1/databases/txn-db/collections/txn-children/documents/forward-child")).status,
    200,
    "the later operation created the record the earlier edge names",
  );
  const edge = await db
    .prepare(
      "SELECT parent_id,child_id FROM platform_record_relations WHERE project_id=? AND database_id='txn-db' " +
        "AND parent_collection_id='txn-parents' AND parent_key='children' AND parent_id='forward-parent'",
    )
    .bind(project)
    .all();
  assert.deepEqual(edge.results, [{ parent_id: "forward-parent", child_id: "forward-child" }]);
  passed("forward_relation_reference");

  // A forward reference that names nothing in the transaction is still refused: the edge trigger
  // aborts the commit batch, the transaction is marked failed like the reference's relationship
  // exception, and no record, edge or event is written.
  const dangling = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(dangling.status, 201);
  const danglingTxn = dangling.body.$id;
  const danglingEvents = await count(db, "SELECT coalesce(max(id),0) AS n FROM platform_outbox WHERE project_id=?", project);
  const danglingStage = await request("/v1/databases/transactions/" + danglingTxn + "/operations", {
    method: "POST",
    body: {
      operations: [
        {
          action: "create",
          databaseId: "txn-db",
          collectionId: "txn-parents",
          documentId: "dangling-parent",
          data: { name: "dangling-parent", children: ["missing-child"] },
        },
      ],
    },
  });
  assert.equal(danglingStage.status, 201);
  const danglingCommit = await request("/v1/databases/transactions/" + danglingTxn, {
    method: "PATCH",
    body: { commit: true },
  });
  assert.equal(danglingCommit.status, 400);
  assert.equal(danglingCommit.body.type, "relationship_value_invalid");
  assert.match(danglingCommit.body.message, /does not exist in the related collection/);
  assert.equal(
    (await request("/v1/databases/txn-db/collections/txn-parents/documents/dangling-parent")).status,
    404,
    "the failed commit applies nothing",
  );
  assert.equal(
    await count(
      db,
      "SELECT count(*) AS n FROM platform_record_relations WHERE project_id=? AND parent_id='dangling-parent'",
      project,
    ),
    0,
    "the failed commit writes no edge",
  );
  assert.equal(
    await count(db, "SELECT count(*) AS n FROM platform_outbox WHERE project_id=? AND id>?", project, danglingEvents),
    0,
    "the failed commit publishes no event",
  );
  const danglingRead = await request("/v1/databases/transactions/" + danglingTxn);
  assert.equal(danglingRead.status, 200);
  assert.equal(danglingRead.body.status, "failed");
  assert.equal(danglingRead.body.operations, 1, "the journal of the failed commit is retained");
  const danglingRetry = await request("/v1/databases/transactions/" + danglingTxn, {
    method: "PATCH",
    body: { commit: true },
  });
  assert.equal(danglingRetry.status, 400);
  assert.equal(danglingRetry.body.type, "transaction_not_ready", "the failed transaction is terminal");
  passed("failed_commit_relationship");

  // ------------------------------------------------------------- staged answers carry what was sent

  // `Documents/Upsert.php` answers a staged upsert with `[$id, $collectionId, $databaseId,
  // ...$data]` and the Document model fills the stored fields with '': never the record it replaces.
  const shapes = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 3600 } });
  assert.equal(shapes.status, 201);
  const shapesTxn = shapes.body.$id;
  const replacing = await request("/v1/databases/txn-db/collections/txn-items/documents/seed-a", {
    method: "PUT",
    body: { transactionId: shapesTxn, data: { tag: "seed-a-replaced" } },
  });
  assert.equal(replacing.status, 201);
  assert.deepEqual(
    replacing.body,
    {
      $id: "seed-a",
      $databaseId: "txn-db",
      $collectionId: "txn-items",
      $permissions: ['read("any")'],
      tag: "seed-a-replaced",
      $createdAt: "",
      $updatedAt: "",
      $sequence: "",
    },
    "a staged upsert answers with the submitted data and the inherited permissions only",
  );
  // An operation is staged as sent (`Operations/Create.php`): without `$permissions` its pending
  // view has none.
  const appended = await request("/v1/databases/transactions/" + shapesTxn + "/operations", {
    method: "POST",
    body: {
      operations: [
        { databaseId: "txn-db", collectionId: "txn-items", action: "create", documentId: "ops-bare", data: { tag: "ops-bare" } },
      ],
    },
  });
  assert.equal(appended.status, 201);
  const bare = await request("/v1/databases/txn-db/collections/txn-items/documents/ops-bare?transactionId=" + shapesTxn);
  assert.equal(bare.status, 200);
  assert.equal(bare.body.tag, "ops-bare");
  assert.equal(Object.hasOwn(bare.body, "$permissions"), false, "the pending operation create has no $permissions");
  // The bulk refusal is the general_unauthorized_scope description (`app/config/errors.php`).
  const guestBulk = await request("/v1/databases/txn-db/collections/txn-items/documents", {
    method: "POST",
    secret: null,
    session,
    body: { transactionId: shapesTxn, documents: [{ $id: "guest-bulk", tag: "guest-bulk" }] },
  });
  assert.equal(guestBulk.status, 401);
  assert.equal(guestBulk.body.type, "general_unauthorized_scope");
  assert.equal(
    guestBulk.body.message,
    "The current user or API key does not have the required scopes to access the requested resource.",
  );
  // The bulk actions answer with `Query::parse()`'s own message (`packages/query/src/Query.php`).
  const malformed = await request("/v1/databases/txn-db/collections/txn-items/documents", {
    method: "DELETE",
    body: { queries: ["invalid-query"] },
  });
  assert.equal(malformed.status, 400);
  assert.equal(malformed.body.type, "general_query_invalid");
  assert.equal(malformed.body.message, "Invalid query: Syntax error");
  const scalar = await request("/v1/databases/txn-db/collections/txn-items/documents", {
    method: "DELETE",
    body: { queries: ["7"] },
  });
  assert.equal(scalar.status, 400);
  assert.equal(scalar.body.message, "Invalid query. Must be an array, got integer");
  // `ArrayList(new Operation)` wraps the failing item's description.
  const unknownAction = await request("/v1/databases/transactions/" + shapesTxn + "/operations", {
    method: "POST",
    body: { operations: [{ databaseId: "txn-db", collectionId: "txn-items", action: "unknown", documentId: "x", data: { tag: "x" } }] },
  });
  assert.equal(unknownAction.status, 400);
  assert.equal(
    unknownAction.body.message,
    "Invalid `operations` param: Value must a valid array and Key 'action' must be one of: create, update, upsert, delete, increment, decrement, bulkCreate, bulkUpdate, bulkUpsert, bulkDelete",
  );
  // `Range::getDescription()` prints both bounds through number_format().
  const shortLived = await request("/v1/databases/transactions", { method: "POST", body: { ttl: 59 } });
  assert.equal(shortLived.status, 400);
  assert.equal(shortLived.body.message, "Invalid `ttl` param: Value must be a valid range between 60 and 3,600");
  const rolledBack = await request("/v1/databases/transactions/" + shapesTxn, { method: "PATCH", body: { rollback: true } });
  assert.equal(rolledBack.status, 200);
  passed("staged_answers_carry_what_was_sent");

  // ------------------------------------------------------------------- no orphan staged object

  const orphans = await db
    .prepare(
      `SELECT
         (SELECT count(*) FROM platform_transaction_operations o WHERE NOT EXISTS(
            SELECT 1 FROM platform_transactions t WHERE (t.project_id,t.id)=(o.project_id,o.transaction_id))) AS operations,
         (SELECT count(*) FROM platform_transaction_baselines b WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(b.project_id,b.transaction_id,b.position))) AS baselines,
         (SELECT count(*) FROM platform_transaction_views v WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(v.project_id,v.transaction_id,v.position))) AS views,
         (SELECT count(*) FROM platform_transaction_patches p WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(p.project_id,p.transaction_id,p.position))) AS patches,
         (SELECT count(*) FROM platform_transaction_upsert_specs s WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(s.project_id,s.transaction_id,s.position))) AS upsert_specs,
         (SELECT count(*) FROM platform_transaction_numeric_specs s WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(s.project_id,s.transaction_id,s.position))) AS numeric_specs,
         (SELECT count(*) FROM platform_transaction_upsert_inputs i WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(i.project_id,i.transaction_id,i.operation_position))) AS upsert_inputs,
         (SELECT count(*) FROM platform_transaction_relations r WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(r.project_id,r.transaction_id,r.position))) AS relations,
         (SELECT count(*) FROM platform_transaction_nested_specs n WHERE NOT EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,o.position)=(n.project_id,n.transaction_id,n.position))) AS nested,
         (SELECT count(*) FROM platform_transaction_operator_fences f WHERE NOT EXISTS(
            SELECT 1 FROM platform_transactions t WHERE (t.project_id,t.id)=(f.project_id,f.transaction_id))) AS fences,
         (SELECT count(*) FROM platform_record_delete_plan d WHERE NOT EXISTS(
            SELECT 1 FROM platform_transactions t WHERE (t.project_id,t.id)=(d.project_id,d.scope_id))) AS plans` ,
    )
    .first();
  assert.deepEqual(orphans, {
    operations: 0,
    baselines: 0,
    views: 0,
    patches: 0,
    upsert_specs: 0,
    numeric_specs: 0,
    upsert_inputs: 0,
    relations: 0,
    nested: 0,
    fences: 0,
    plans: 0,
  }, "no staged object outlives its transaction");
  passed("no_orphan_staged_object");

  process.stdout.write(
    JSON.stringify({ suite: "database-transaction-lifecycle-proof", scope: "candidate", status: "passed", scenarios }) +
      "\n",
  );
} finally {
  await runtime.dispose();
}