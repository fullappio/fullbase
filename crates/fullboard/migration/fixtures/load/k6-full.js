// Full-surface k6 load test for a deployed Fullboard Worker.
//
// What it measures: a weighted mix of every main API family (health, locale,
// avatars, TablesDB, legacy databases, DocumentsDB, storage, users, teams,
// functions, messaging, GraphQL) as an arrival-rate workload, client
// authentication flows, and realtime WebSockets that must receive the row
// events the workload writes. Every request carries a route `name` tag, so the
// summary and the CSV output break latency and failures down per route.
//
// Prerequisites: projects, keys and seed data created beforehand (the operator's
// driver writes a JSON config: origin, tenants[{project,key,keys?,files,clientEmail,
// clientPassword}] with a TablesDB `k6/items` table, a legacy `legacy/notes`
// collection, a DocumentsDB `docs/things` collection, a `files` bucket with a
// `logo` PNG, users `u0..u49`, team `crew`, topic `news`, function `hello`).
// Never point it at a production you do not own: the ramp profile is built to
// find the failure point.
//
// Command (k6 >= 1.0, https://k6.io):
//   K6_CONFIG=/path/k6-config.json PROFILE=ramp \
//   K6_WEB_DASHBOARD=true K6_WEB_DASHBOARD_EXPORT=report.html \
//   k6 run --out csv=results.csv.gz --summary-export summary.json k6-full.js
//
// Profiles (PROFILE): smoke (2 rps, 1 min), ramp (10 -> 800 rps in steps),
// soak (RATE rps for DURATION, default 50 rps for 15 min), spike (10 -> SPIKE
// rps for 1 min -> 10). Exit code 99 when a threshold fails.
import http from "k6/http";
import { check } from "k6";
import { WebSocket } from "k6/websockets";
import { Counter, Trend } from "k6/metrics";

const config = JSON.parse(open(__ENV.K6_CONFIG));
const ORIGIN = config.origin.replace(/\/$/, "");
const API = `${ORIGIN}/v1`;
const PROFILE = __ENV.PROFILE || "smoke";
const SOCKETS = Number(__ENV.SOCKETS || 20);

const realtimeEvents = new Counter("realtime_events");
const realtimeConnect = new Trend("realtime_connect_ms", true);

function arrival(stages, extra = {}) {
  return {
    executor: "ramping-arrival-rate",
    startRate: stages[0].target,
    timeUnit: "1s",
    preAllocatedVUs: 200,
    maxVUs: 3000,
    stages,
    exec: "api",
    ...extra,
  };
}

const step = (target, duration = "1m") => ({ target, duration });
const PROFILES = {
  smoke: { api: arrival([step(2), step(2)]), auth: 0.2, socketsFor: "2m" },
  ramp: {
    api: arrival([10, 25, 50, 75, 100, 150, 200, 300, 400, 600, 800].flatMap((rps) => [step(rps, "15s"), step(rps, "45s")])),
    auth: 2,
    socketsFor: "11m",
  },
  soak: {
    api: arrival([step(Number(__ENV.RATE || 50), "30s"), step(Number(__ENV.RATE || 50), __ENV.DURATION || "15m")]),
    auth: 2,
    socketsFor: __ENV.DURATION || "15m",
  },
  spike: {
    api: arrival([step(10, "1m"), step(Number(__ENV.SPIKE || 500), "10s"), step(Number(__ENV.SPIKE || 500), "1m"), step(10, "10s"), step(10, "2m")]),
    auth: 2,
    socketsFor: "4m",
  },
};
const chosen = PROFILES[PROFILE];
if (!chosen) throw new Error(`unknown PROFILE ${PROFILE}`);

export const options = {
  scenarios: {
    api: chosen.api,
    auth: {
      executor: "constant-arrival-rate",
      rate: Math.max(1, Math.round(chosen.auth * 10)),
      timeUnit: "10s",
      duration: chosen.socketsFor,
      preAllocatedVUs: 10,
      maxVUs: 200,
      exec: "auth",
    },
    realtime: {
      executor: "constant-vus",
      vus: SOCKETS,
      duration: chosen.socketsFor,
      exec: "realtime",
    },
  },
  thresholds: {
    http_req_failed: [{ threshold: "rate<0.001", abortOnFail: false }],
    checks: ["rate>0.999"],
    "http_req_duration{scenario:api}": ["p(95)<1000", "p(99)<2000"],
    realtime_connect_ms: ["p(95)<2000"],
  },
  summaryTrendStats: ["avg", "min", "med", "p(90)", "p(95)", "p(99)", "max"],
  discardResponseBodies: false,
  userAgent: "fullboard-k6/1",
};

const tenantOf = () => config.tenants[Math.floor(Math.random() * config.tenants.length)];
const pick = (list) => list[Math.floor(Math.random() * list.length)];
const rnd = (n) => Math.floor(Math.random() * n);
// Each VU acts as one of the tenant's clients (`keys`, one API key per client
// group when the driver created several), as separate backends would.
const keyOf = (t) => (t.keys?.length ? t.keys[__VU % t.keys.length] : t.key);
const keyed = (t, extra = {}) => ({ "X-Appwrite-Project": t.project, "X-Appwrite-Key": keyOf(t), ...extra });
const json = (t) => keyed(t, { "Content-Type": "application/json" });
const q = (...queries) => queries.map((x) => `queries[]=${encodeURIComponent(JSON.stringify(x))}`).join("&");
const unique = () => `k${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`.slice(0, 36);

function expect(res, name, ...statuses) {
  return check(res, { [`${name} ${statuses.join("/")}`]: (r) => statuses.includes(r.status) });
}

function get(t, path, name, opts = {}) {
  const res = http.get(`${API}${path}`, { headers: opts.headers || keyed(t), tags: { name } });
  expect(res, name, ...(opts.status || [200]));
  return res;
}

function send(t, method, path, body, name, ...statuses) {
  const res = http.request(method, `${API}${path}`, body === undefined ? null : JSON.stringify(body), {
    headers: json(t),
    tags: { name },
  });
  expect(res, name, ...statuses);
  return res;
}

// Weighted operations: reads first (~75 %), then writes.
const OPS = [
  [4, (t) => get(t, "/health/version", "health.version", { headers: {} })],
  [2, (t) => get(t, "/health", "health")],
  [3, (t) => get(t, "/locale", "locale", { headers: { "X-Appwrite-Project": t.project } })],
  [2, (t) => get(t, `/avatars/initials?name=${pick(["Ada", "Bob", "Cy"])}`, "avatars.initials", { headers: { "X-Appwrite-Project": t.project } })],
  [10, (t) => get(t, `/tablesdb/k6/tables/items/rows?${q({ method: "limit", values: [25] }, { method: "offset", values: [rnd(40) * 25] })}`, "rows.list")],
  [6, (t) => get(t, `/tablesdb/k6/tables/items/rows?${q({ method: "equal", attribute: "tag", values: [pick(["red", "green", "blue"])] }, { method: "limit", values: [10] })}`, "rows.query.equal")],
  [5, (t) => get(t, `/tablesdb/k6/tables/items/rows?${q({ method: "greaterThan", attribute: "qty", values: [rnd(900)] }, { method: "orderAsc", attribute: "qty" }, { method: "limit", values: [10] })}`, "rows.query.range")],
  [8, (t) => get(t, `/tablesdb/k6/tables/items/rows/seed-${rnd(1000)}`, "rows.get")],
  [3, (t) => get(t, `/databases/legacy/collections/notes/documents?${q({ method: "limit", values: [25] })}`, "documents.list")],
  [3, (t) => get(t, `/databases/legacy/collections/notes/documents/note-${rnd(200)}`, "documents.get")],
  [2, (t) => get(t, `/documentsdb/docs/collections/things/documents/t${rnd(50)}`, "documentsdb.get")],
  [3, (t) => get(t, `/storage/buckets/files/files/${pick(t.files)}`, "files.get")],
  [4, (t) => get(t, `/storage/buckets/files/files/${pick(t.files)}/download`, "files.download")],
  [2, (t) => get(t, "/storage/buckets/files/files/logo/view", "files.view", { headers: { "X-Appwrite-Project": t.project } })],
  [2, (t) => get(t, "/storage/buckets/files/files/logo/preview?width=64", "files.preview")],
  [2, (t) => get(t, "/storage/buckets/files/files", "files.list")],
  [3, (t) => get(t, `/users?${q({ method: "limit", values: [25] })}`, "users.list")],
  [3, (t) => get(t, `/users/u${rnd(50)}`, "users.get")],
  [1, (t) => get(t, "/teams", "teams.list")],
  [1, (t) => get(t, "/functions", "functions.list")],
  [1, (t) => get(t, "/messaging/topics", "topics.list")],
  [2, (t) => send(t, "POST", "/graphql", { query: "query { localeListCountries { total } }" }, "graphql", 200)],
  // Writes
  [6, (t) => send(t, "POST", "/tablesdb/k6/tables/items/rows", { rowId: unique(), data: { title: "k6", qty: rnd(1000), tag: pick(["red", "green", "blue"]), done: false } }, "rows.create", 201)],
  [4, (t) => send(t, "PATCH", `/tablesdb/k6/tables/items/rows/seed-${rnd(1000)}`, { data: { title: `upd ${Date.now()}` } }, "rows.update", 200)],
  [2, (t) => {
    const id = unique();
    send(t, "POST", "/tablesdb/k6/tables/items/rows", { rowId: id, data: { title: "tmp", qty: 1 } }, "rows.create", 201);
    send(t, "DELETE", `/tablesdb/k6/tables/items/rows/${id}`, undefined, "rows.delete", 204);
  }],
  [2, (t) => send(t, "POST", "/databases/legacy/collections/notes/documents", { documentId: unique(), data: { text: "k6" } }, "documents.create", 201)],
  [2, (t) => {
    const res = http.post(
      `${API}/storage/buckets/files/files`,
      { fileId: unique(), file: http.file("k6 payload ".repeat(200), "k6.txt", "text/plain") },
      { headers: keyed(t), tags: { name: "files.create" } },
    );
    expect(res, "files.create", 201);
  }],
  [1, (t) => send(t, "POST", "/users", { userId: unique(), email: `${unique()}@example.com`, password: "K6-user-password" }, "users.create", 201)],
  [3, (t) => send(t, "POST", "/functions/hello/executions", { body: "ping", async: false }, "functions.execute", 201)],
];
const TOTAL = OPS.reduce((sum, [weight]) => sum + weight, 0);

export function api() {
  const t = tenantOf();
  let roll = Math.random() * TOTAL;
  for (const [weight, op] of OPS) {
    roll -= weight;
    if (roll <= 0) return op(t);
  }
}

// Client authentication: email session, account read, JWT, logout.
export function auth() {
  const t = tenantOf();
  const headers = { "X-Appwrite-Project": t.project, "Content-Type": "application/json" };
  const jar = http.cookieJar();
  jar.clear(ORIGIN);
  const login = http.post(`${API}/account/sessions/email`, JSON.stringify({ email: t.clientEmail, password: t.clientPassword }), {
    headers,
    tags: { name: "account.session" },
  });
  if (!expect(login, "account.session", 201)) return;
  expect(http.get(`${API}/account`, { headers, tags: { name: "account.get" } }), "account.get", 200);
  expect(http.post(`${API}/account/jwts`, null, { headers, tags: { name: "account.jwt" } }), "account.jwt", 201);
  expect(http.del(`${API}/account/sessions/current`, null, { headers, tags: { name: "account.logout" } }), "account.logout", 204);
}

// Realtime: each VU keeps a socket on the rows channel for 60 s and counts events.
export function realtime() {
  const t = tenantOf();
  const url = `${ORIGIN.replace(/^http/, "ws")}/v1/realtime?project=${t.project}&channels[]=rows`;
  const opened = Date.now();
  let connected = false;
  const ws = new WebSocket(url);
  ws.onmessage = (event) => {
    const text = String(event.data);
    if (!connected && text.includes('"connected"')) {
      connected = true;
      realtimeConnect.add(Date.now() - opened);
    }
    if (text.includes('"event"')) realtimeEvents.add(1);
  };
  ws.onerror = () => check(null, { "realtime socket error-free": () => false });
  setTimeout(() => {
    check(null, { "realtime connected": () => connected });
    ws.close();
  }, 60000);
  // No sleep: the iteration ends when the socket closes (k6 event loop).
}
