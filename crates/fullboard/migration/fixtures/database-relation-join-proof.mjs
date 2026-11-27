// Relation join proof: a `join` / `innerJoin` is an existence filter over the
// joined collection and reuses the joined rows' document ACL. A client only
// sees a main row when the caller can read the joined row; an API key sees all.
//
// Usage:
//   node crates/fullboard/migration/fixtures/database-relation-join-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>
//
// Apply the bundle's migrations to the persistence directory first. The proof
// creates its project, user, database, collections and records through HTTP.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node database-relation-join-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const project = "parity-relation-join";
const key = "standard_synthetic_parity_relation_join";
const email = "join-proof@example.test";
const password = "join-proof-password";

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
    queueProducers: { EVENTS: "relation-join-events" },
    queueConsumers: { "relation-join-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", _APP_OPENSSL_KEY_V1: "synthetic-relation-join-key" },
  }),
);

let database;
let orders;
let payments;

async function request(method, path, { json, cookie, status = 200, guest = false } = {}) {
  const headers = { "x-appwrite-project": project };
  if (cookie) {
    headers.cookie = cookie;
  } else if (!guest) {
    headers["x-appwrite-key"] = key;
  }
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { body: text ? JSON.parse(text) : null, headers: response.headers };
}

const query = (method, attribute, values, alias) =>
  JSON.stringify({ method, attribute, ...(alias ? { alias } : {}), values });
const ids = (body) => body.documents.map((row) => row.$id);

async function listWith(collection, queries, cookie, status = 200) {
  const headers = { "x-appwrite-project": project };
  if (cookie) {
    headers.cookie = cookie;
  } else {
    headers["x-appwrite-key"] = key;
  }
  const params = new URLSearchParams();
  for (const entry of queries) {
    params.append("queries[]", entry);
  }
  const response = await runtime.dispatchFetch(
    `http://127.0.0.1/v1/databases/${database}/collections/${collection}/documents?${params}`,
    { headers },
  );
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`list ${collection}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

async function attribute(collection, type, definition) {
  await request("POST", `/databases/${database}/collections/${collection}/attributes/${type}`, {
    status: 202,
    // Every non-relationship attribute route declares `required` non-optional in the reference.
    json: type === "relationship" ? definition : { required: false, ...definition },
  });
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const state = await request("GET", `/databases/${database}/collections/${collection}/attributes/${definition.key}`);
    if (state.body.status === "available") return;
    if (state.body.status === "failed") throw new Error(`attribute ${definition.key} failed: ${state.body.error}`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`attribute ${definition.key} did not become available`);
}

async function record(collection, documentId, data, permissions = []) {
  await request("POST", `/databases/${database}/collections/${collection}/documents`, {
    status: 201,
    json: { documentId, data, permissions },
  });
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id, secret_digest, scopes) VALUES(?, ?, ?)")
      .bind(
        project,
        digest,
        JSON.stringify([
          "databases.read", "databases.write",
          "collections.read", "collections.write",
          "documents.read",
          "documents.write",
          "users.read",
          "users.write",
        ]),
      ),
  ]);

  const user = await request("POST", "/users", {
    status: 201,
    json: { userId: "join-client", email, password, name: "Join client" },
  });
  const userId = user.body.$id;
  const session = await request("POST", "/account/sessions/email", {
    json: { email, password },
    guest: true,
    status: 201,
  });
  const cookie = session.headers.get("set-cookie")?.split(";")[0];
  assert.ok(cookie, "a session cookie is required for the client half");

  database = "relation-join-db";
  orders = "orders";
  payments = "payments";
  await request("POST", "/databases", { status: 201, json: { databaseId: database, name: database } });
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: {
      collectionId: orders,
      name: orders,
      documentSecurity: true,
      permissions: [`read("user:${userId}")`],
    },
  });
  await request("POST", `/databases/${database}/collections`, {
    status: 201,
    json: { collectionId: payments, name: payments, documentSecurity: true, permissions: [] },
  });
  await attribute(orders, "string", { key: "item", size: 128 });
  await attribute(orders, "string", { key: "paymentRef", size: 36 });
  await attribute(payments, "string", { key: "orderId", size: 36 });
  await attribute(payments, "integer", { key: "amount" });

  await record(orders, "order-visible", { item: "visible", paymentRef: "payment-visible" }, [
    `read("user:${userId}")`,
  ]);
  await record(orders, "order-hidden", { item: "hidden", paymentRef: "payment-hidden" }, [
    `read("user:${userId}")`,
  ]);
  await record(orders, "order-unpaid", { item: "unpaid", paymentRef: "missing" }, [
    `read("user:${userId}")`,
  ]);
  await record(payments, "payment-visible", { orderId: "order-visible", amount: 100 }, [
    `read("user:${userId}")`,
  ]);
  await record(payments, "payment-hidden", { orderId: "order-hidden", amount: 999 }, [
    `read("user:someone-else")`,
  ]);

  const join = (type = "join", alias = "pay", collection = payments) =>
    query(type, collection, [query("on", "", ["paymentRef", "=", "$id"])], alias);

  // A server key is privileged and sees both joined rows.
  let all = await listWith(orders, [join()]);
  assert.deepEqual(ids(all).sort(), ["order-hidden", "order-visible"], "API key sees both joined orders");

  // The client can read both orders and only payment-visible. The join drops
  // order-hidden because its child is unreadable, and order-unpaid because the
  // join is an inner join.
  let client = await listWith(orders, [join()], cookie);
  assert.deepEqual(ids(client), ["order-visible"], "the unreadable child removes its main row");
  assert.equal(client.total, 1);
  assert.doesNotMatch(JSON.stringify(client), /999/, "the hidden payment never leaks");

  // The same join reversed on the child key works through `$id`.
  client = await listWith(payments, [query("join", orders, [query("on", "", ["$id", "=", "paymentRef"])], "ord")], cookie);
  assert.deepEqual(ids(client).sort(), ["payment-visible"]);

  // Supported join forms are explicit; unsupported shapes are a documented 501.
  const left = await listWith(orders, [join("leftJoin")], null, 501);
  assert.equal(left.type, "general_query_unsupported");
  const cross = await listWith(orders, [query("crossJoin", payments, [], "pay")], null, 501);
  assert.equal(cross.type, "general_query_unsupported");

  // A join to a collection that does not exist fails before the read rather
  // than silently dropping every row.
  const missing = await listWith(orders, [join("join", "ghost", "no-such-collection")], null, 404);
  assert.equal(missing.type, "collection_not_found");

  console.log("database-relation-join-proof: all checks passed");
} finally {
  await runtime.dispose();
}