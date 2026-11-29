// Per-project storage (docs/per-project-storage.md, stage 1).
//
// `ProjectStore` is a SQLite-backed Durable Object holding one project's tables.
// It runs the unchanged Rust handlers with a `PLATFORM` binding that is a
// D1-shaped facade over its own `ctx.storage.sql`: the `worker` crate binds D1
// structurally (`prepare`, `bind`, `first`, `all`, `run`, `raw`, `batch`,
// `exec`) and checks the binding's constructor name, so the facade class is
// named `D1Database`.
//
// Not wired into `entry.mjs` yet: the stage-1 proof
// (`migration/fixtures/project-store-proof.mjs`) drives it in Miniflare.

/** D1 binds `true`/`false` as 1/0 and returns BLOBs as arrays of bytes. */
function bindable(value) {
  if (value === undefined) throw new TypeError("D1_TYPE_ERROR: Type 'undefined' not supported for value 'undefined'");
  if (typeof value === "boolean") return value ? 1 : 0;
  if (ArrayBuffer.isView(value)) return value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength);
  return value;
}

/**
 * A D1-shaped error. The `worker` crate shows a D1 error by its `cause`
 * (`D1Error`'s `Display`), as D1 sets it; an error without one reaches the Rust
 * code as "undefined", which hides constraint failures and overloads.
 */
export function d1Error(error) {
  if (error instanceof Error && error.cause instanceof Error) return error;
  const message = String(error?.message ?? error);
  return new Error(message, { cause: new Error(message) });
}

function d1Row(row) {
  for (const key of Object.keys(row)) {
    const value = row[key];
    if (value instanceof ArrayBuffer) row[key] = Array.from(new Uint8Array(value));
  }
  return row;
}

// `_APP_STORE_SQL_PROFILE=<rows>`: log every store statement that reads at
// least that many rows (diagnostics; off by default). Only the statement text
// is logged: bound values may hold digests and personal data.
let profileRows = 0;

class D1PreparedStatement {
  constructor(database, query, params = []) {
    this.database = database;
    this.query = query;
    this.params = params;
  }

  bind(...values) {
    return new D1PreparedStatement(this.database, this.query, values.map(bindable));
  }

  /** Runs the statement synchronously and returns a D1 result. */
  execute() {
    const sql = this.database.sql;
    let cursor;
    let results;
    try {
      cursor = sql.exec(this.query, ...this.params);
      results = cursor.toArray().map(d1Row);
    } catch (error) {
      throw d1Error(error);
    }
    if (profileRows > 0 && cursor.rowsRead >= profileRows) {
      console.log(JSON.stringify({ event: "store_sql", rows_read: cursor.rowsRead, rows_written: cursor.rowsWritten, query: this.query.replace(/\s+/g, " ").slice(0, 4000) }));
    }
    const status = sql.exec("SELECT changes() AS changes, last_insert_rowid() AS id").one();
    return {
      success: true,
      results,
      meta: {
        changes: status.changes,
        last_row_id: status.id,
        changed_db: cursor.rowsWritten > 0,
        rows_read: cursor.rowsRead,
        rows_written: cursor.rowsWritten,
        duration: 0,
        size_after: 0,
        served_by: "project-store",
      },
    };
  }

  async all() {
    return this.execute();
  }

  async run() {
    return this.execute();
  }

  async first(column) {
    const [row] = this.execute().results;
    if (row === undefined) return null;
    if (column === undefined || column === null) return row;
    if (!(column in row)) throw new Error(`D1_COLUMN_NOTFOUND: Column not found (${column})`);
    return row[column];
  }

  async raw(options = {}) {
    const sql = this.database.sql;
    let cursor;
    let rows;
    try {
      cursor = sql.exec(this.query, ...this.params);
      rows = cursor.raw().toArray().map((row) => row.map((value) => (value instanceof ArrayBuffer ? Array.from(new Uint8Array(value)) : value)));
    } catch (error) {
      throw d1Error(error);
    }
    return options.columnNames ? [cursor.columnNames, ...rows] : rows;
  }
}

/** The D1 surface the Rust code uses, over one Durable Object's SQLite. */
export class D1Database {
  constructor(storage) {
    this.storage = storage;
    this.sql = storage.sql;
  }

  prepare(query) {
    return new D1PreparedStatement(this, query);
  }

  /** D1 runs a batch as one transaction: all statements or none. */
  async batch(statements) {
    return this.storage.transactionSync(() => statements.map((statement) => statement.execute()));
  }

  async exec(query) {
    const started = Date.now();
    const cursor = this.sql.exec(query);
    for (const _ of cursor) {
      // drain
    }
    return { count: 1, duration: Date.now() - started };
  }

  async dump() {
    throw new Error("D1 dump is not available in a project store");
  }

  withSession() {
    return this;
  }
}
Object.defineProperty(D1Database, "name", { value: "D1Database" });

/**
 * Apply the store schema once: `migrations` is the ordered list of
 * `{ name, sql }` the D1 database receives. Applied names are recorded like
 * Wrangler's `d1_migrations`, so a store upgrades by the same files.
 */
/**
 * A Durable Object's `sql.exec` refuses a trailing chunk with no statement, so
 * comment lines after a file's last statement (0106) are dropped.
 */
function executable(text) {
  const end = text.lastIndexOf(";");
  if (end < 0) return text;
  const tail = text.slice(end + 1);
  return tail.split("\n").every((line) => !line.trim() || line.trim().startsWith("--")) ? text.slice(0, end + 1) : text;
}

export function applyMigrations(storage, migrations) {
  const sql = storage.sql;
  sql.exec("CREATE TABLE IF NOT EXISTS d1_migrations (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)");
  const applied = new Set(sql.exec("SELECT name FROM d1_migrations").toArray().map((row) => row.name));
  for (const { name, sql: text } of migrations) {
    if (applied.has(name)) continue;
    storage.transactionSync(() => {
      sql.exec(executable(text));
      sql.exec("INSERT INTO d1_migrations (name) VALUES (?)", name);
    });
  }
}

const INTERNAL_HOST = "store.internal";
const STORE_SET_TTL_MS = 60_000;
const CONSOLE_TABLES = ["platform_projects", "platform_teams", "platform_users", "platform_memberships", "platform_sessions"];

/** Columns a row can be inserted with (no generated column). */
function insertableColumns(sql, table) {
  return sql
    .exec(`SELECT name, type, hidden FROM pragma_table_xinfo('${table}')`)
    .toArray()
    .filter((column) => column.hidden === 0);
}

/** Insert D1 rows (BLOBs arrive as byte arrays) into a store table. */
function insertRows(sql, table, rows, conflict = "") {
  if (rows.length === 0) return;
  const columns = insertableColumns(sql, table);
  const names = new Set(columns.map((column) => column.name));
  const blobs = new Set(columns.filter((column) => /BLOB/i.test(column.type)).map((column) => column.name));
  for (const row of rows) {
    const keys = Object.keys(row).filter((key) => names.has(key));
    const values = keys.map((key) => (blobs.has(key) && Array.isArray(row[key]) ? new Uint8Array(row[key]).buffer : row[key]));
    sql.exec(`INSERT ${conflict} INTO "${table}" (${keys.map((key) => `"${key}"`).join(",")}) VALUES (${keys.map(() => "?").join(",")})`, ...values);
  }
}

// project id -> { state: "d1" | "store" | "migrating", at }.
const storeSet = new Map();
const UNKNOWN_TTL_MS = 5_000;

function routingTtl(env) {
  const configured = Number(env._APP_STORE_ROUTING_TTL_MS);
  return Number.isFinite(configured) && configured >= 0 ? configured : STORE_SET_TTL_MS;
}

/**
 * Where one project's requests go: `store`, `migrating` (503 while it moves) or
 * `d1`, read from D1 once a minute per isolate and project. A per-project read
 * (not a list of store projects) means a project adopted by its store on
 * another isolate is never routed to D1 by a list read before it existed.
 */
async function projectStorage(env, project) {
  const cached = storeSet.get(project);
  if (cached && Date.now() - cached.at < (cached.known ? routingTtl(env) : Math.min(routingTtl(env), UNKNOWN_TTL_MS))) return cached.state;
  const row = await env.PLATFORM.prepare(
    `SELECT p.storage,
            EXISTS (SELECT 1 FROM platform_store_migrations m
                    WHERE m.project_id = p.id AND m.state IN ('draining', 'copying', 'switching')) AS moving
     FROM platform_projects p WHERE p.id = ?1`,
  )
    .bind(project)
    .first();
  const state = !row ? "d1" : row.moving ? "migrating" : row.storage === "store" ? "store" : "d1";
  storeSet.set(project, { state, known: Boolean(row), at: Date.now() });
  return state;
}

function remember(project, state) {
  storeSet.set(project, { state, known: true, at: Date.now() });
}

/**
 * The store project a request belongs to, or null for the shared D1 path. A
 * project-scoped request names its project in `X-Appwrite-Project` (or the
 * realtime `project` parameter); a console request manages one through
 * `/v1/projects/{id}/…` or `/v1/organization/projects/{id}/…`. A project's own deletion stays on the D1 path, which
 * owns the organization listing; the store is wiped after it (`afterShared`).
 */
/** Hosts only the Worker uses to reach its objects; a client request for one is refused. */
export function internalHost(request) {
  const host = new URL(request.url).hostname;
  return host === INTERNAL_HOST || host === "realtime.internal";
}

export async function storeTarget(request, env) {
  if (!env.PROJECT_STORE) return null;
  const url = new URL(request.url);
  let project = request.headers.get("x-appwrite-project") || url.searchParams.get("project") || "";
  const managed = url.pathname.match(/^\/v1\/(?:organization\/)?projects\/([^/]+)(\/.*)?$/);
  if ((project === "console" || project === "") && managed) {
    if (!managed[2] && request.method === "DELETE") return null;
    project = decodeURIComponent(managed[1]);
  }
  if (!project || project === "console") return null;
  const state = await projectStorage(env, project);
  return state === "d1" ? null : { project, state };
}

/** The answer for a project that is being moved into its store. */
export function migratingResponse() {
  return Response.json(
    {
      message: "The project is being moved to dedicated storage. Please retry the request.",
      code: 503,
      type: "general_service_unavailable",
      version: "2.7.2",
    },
    { status: 503, headers: { "Retry-After": "30" } },
  );
}

function storeStub(env, project) {
  return env.PROJECT_STORE.get(env.PROJECT_STORE.idFromName(project));
}

/** Forward a request to its project's store. */
export function forwardToStore(env, project, request) {
  const forwarded = new Request(request);
  forwarded.headers.set("x-fullboard-store-project", project);
  return storeStub(env, project).fetch(forwarded);
}

/**
 * After a response on the shared D1 path: a new project is adopted by its store
 * when `_APP_PROJECT_STORAGE` is `store`, and a deleted store project's object
 * is wiped.
 */
export async function afterShared(env, request, response) {
  if (!env.PROJECT_STORE || response.status >= 300) return response;
  const url = new URL(request.url);
  const creation = url.pathname === "/v1/projects" || url.pathname === "/v1/organization/projects";
  if (request.method === "POST" && creation) {
    const body = await response.clone().json();
    if (newProjectsInStores(env, body.$id)) await adopt(env, body.$id);
  }
  const deleted = request.method === "DELETE" && url.pathname.match(/^\/v1\/(?:organization\/)?projects\/([^/]+)$/);
  if (deleted) {
    const project = decodeURIComponent(deleted[1]);
    if ((await projectStorage(env, project)) === "store") {
      await storeStub(env, project).fetch(new Request(`https://${INTERNAL_HOST}/wipe`, { method: "POST", headers: { "x-fullboard-store-project": project } }));
      storeSet.delete(project);
    }
  }
  return response;
}

/**
 * `_APP_PROJECT_STORAGE`: `d1` (default) keeps new projects in the shared D1,
 * `store` puts every new project in its own store, and `prefix:<text>` only
 * new projects whose id starts with `<text>` (a staged rollout).
 */
function newProjectsInStores(env, project) {
  const mode = String(env._APP_PROJECT_STORAGE ?? "d1");
  if (mode === "store") return true;
  return mode.startsWith("prefix:") && mode.length > 7 && String(project).startsWith(mode.slice(7));
}

/** Move a new project's rows from D1 into its store and flag it. */
async function adopt(env, project) {
  const tables = await env.PLATFORM.prepare(
    `SELECT m.name FROM sqlite_master m
     WHERE m.type = 'table' AND m.name LIKE 'platform_%'
       AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name = 'project_id')`,
  ).all();
  const payload = { project: (await env.PLATFORM.prepare("SELECT * FROM platform_projects WHERE id = ?1").bind(project).all()).results, tables: {} };
  for (const { name } of tables.results) {
    const rows = (await env.PLATFORM.prepare(`SELECT * FROM "${name}" WHERE project_id = ?1`).bind(project).all()).results;
    if (rows.length > 0) payload.tables[name] = rows;
  }
  const response = await storeStub(env, project).fetch(
    new Request(`https://${INTERNAL_HOST}/adopt`, {
      method: "POST",
      headers: { "x-fullboard-store-project": project, "content-type": "application/json" },
      body: JSON.stringify(payload),
    }),
  );
  if (!response.ok) throw new Error(`store adoption of ${project} failed: ${response.status} ${await response.text()}`);
  const deletions = Object.keys(payload.tables).map((name) => env.PLATFORM.prepare(`DELETE FROM "${name}" WHERE project_id = ?1`).bind(project));
  await env.PLATFORM.batch([env.PLATFORM.prepare("UPDATE platform_projects SET storage = 'store' WHERE id = ?1").bind(project), ...deletions]);
  remember(project, "store");
}

// ---- Change capture and replica application -------------------------------

const CHANGELOG_KEPT = 50_000;
// Replica scaling: how often the primary checks, over which window it counts
// reads, and how long the load must stay low before replicas are retired.
const SCALE_CHECK_MS = 2_000;
const SCALE_WINDOW_MS = 10_000;
const SCALE_DOWN_AFTER_MS = 60_000;
// Replicas kept above the measured read rate, so a rising load is met while new replicas copy.
const SCALE_HEADROOM = 1.5;

/**
 * `_APP_STORE_CONSISTENCY`: `strict` (default) makes every read see every
 * answered write; `session` is Cloudflare D1's read-replication model, where a
 * client always sees its own writes (a bookmark per client, `StoreBookmarks`)
 * and other clients' writes once shipped, and writes never wait for replicas.
 */
function sessionConsistency(env) {
  return String(env._APP_STORE_CONSISTENCY ?? "strict") === "session";
}

/** How often a replica applies its received shipments under session consistency (`_APP_STORE_REPLICA_APPLY_MS`). */
function applyInterval(env) {
  const configured = Number(env._APP_STORE_REPLICA_APPLY_MS ?? 200);
  return Number.isFinite(configured) && configured >= 0 ? Math.min(configured, 2_000) : 200;
}

/** How long the read load must stay low before replicas are retired (`_APP_STORE_SCALE_DOWN_AFTER_MS`). */
function scaleDownAfter(env) {
  const configured = Number(env._APP_STORE_SCALE_DOWN_AFTER_MS ?? SCALE_DOWN_AFTER_MS);
  return Number.isFinite(configured) && configured >= 0 ? configured : SCALE_DOWN_AFTER_MS;
}

/** `_APP_STORE_READ_REPLICAS` (maximum), `_APP_STORE_REPLICAS_MIN`, `_APP_STORE_REPLICA_TARGET_RPS`. */
function replicaLimits(env) {
  const configured = Number(env._APP_STORE_READ_REPLICAS ?? 0);
  const max = Number.isInteger(configured) && configured > 0 ? Math.min(configured, 32) : 0;
  const floor = Number(env._APP_STORE_REPLICAS_MIN ?? max);
  const min = max === 0 ? 0 : Math.min(Math.max(Number.isInteger(floor) ? floor : max, 1), max);
  const rate = Number(env._APP_STORE_REPLICA_TARGET_RPS ?? 100);
  const target = Number.isFinite(rate) && rate > 0 ? rate : 100;
  return { min, max, target };
}

// A replica's read lease, and the clock-skew margin a replica keeps from its
// end (docs/per-project-storage.md §7).
const DEFAULT_LEASE_MS = 250;
const LEASE_SKEW_MS = 50;
// Rows per page of a new replica's first copy.
const SNAPSHOT_PAGE_ROWS = 1_000;
// Log entries in one shipment: a replica far behind takes several.
const SHIPMENT_MAX_ENTRIES = 2_000;
// How long a read waits for a shipment on its way before the replica pulls.
const FENCE_WAIT_MS = 250;

/**
 * Tables only the primary reads: the event pipeline's bookkeeping (outbox,
 * delivery log, function event origins and payloads, realtime ACL snapshots)
 * and a delete's working plan. A write request changes several of their rows
 * for each row of data, and no request reads them outside the object (the
 * queue, the realtime fan-out) or outside a request that already writes. They
 * are not mirrored, and a statement naming one always runs on the primary.
 */
export const PRIMARY_ONLY_TABLES = [
  "platform_event_log",
  "platform_function_event_origins",
  "platform_function_event_payloads",
  "platform_outbox",
  "platform_realtime_acl",
  "platform_record_delete_plan",
];
const PRIMARY_ONLY = new Set(PRIMARY_ONLY_TABLES);
const NAMES_PRIMARY_ONLY = new RegExp(`\\b(?:${PRIMARY_ONLY_TABLES.join("|")})\\b`, "i");

/** Ordinary tables a replica mirrors: not FTS virtual or shadow tables, not the store's own, not primary-only. */
function replicatedTables(sql) {
  // The store's own tables start with `_`; SQLite's start with `sqlite_`.
  const tables = sql
    .exec("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND substr(name, 1, 1) <> '_' AND substr(name, 1, 7) <> 'sqlite_' AND name <> 'd1_migrations'")
    .toArray();
  const virtual = tables.filter((table) => /^CREATE VIRTUAL/i.test(table.sql ?? "")).map((table) => table.name);
  const names = tables
    .map((table) => table.name)
    .filter((name) => !virtual.includes(name) && !virtual.some((parent) => name.startsWith(`${parent}_`)) && !PRIMARY_ONLY.has(name))
    .sort();
  // Parents before children: a replica's first copy commits table by table,
  // and foreign keys are always enforced in a Durable Object.
  // Foreign keys from the schema text: production SQLite refuses the
  // `pragma_foreign_key_list` table function inside a Durable Object.
  const parents = new Map(names.map((name) => [name, []]));
  for (const table of tables) {
    if (!parents.has(table.name)) continue;
    for (const match of (table.sql ?? "").matchAll(/REFERENCES\s+"?([A-Za-z0-9_]+)"?/gi)) {
      if (parents.has(match[1]) && match[1] !== table.name) parents.get(table.name).push(match[1]);
    }
  }
  const ordered = [];
  const visiting = new Set();
  const visit = (name) => {
    if (ordered.includes(name) || visiting.has(name)) return;
    visiting.add(name);
    for (const parent of parents.get(name)) visit(parent);
    visiting.delete(name);
    ordered.push(name);
  };
  for (const name of names) visit(name);
  return ordered;
}

function virtualTables(sql) {
  return sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' AND sql LIKE 'CREATE VIRTUAL%'").toArray().map((row) => row.name);
}

/** Primary: every row change of a mirrored table is noted in `_changelog`. */
function installChangeCapture(sql) {
  for (const table of PRIMARY_ONLY_TABLES) {
    for (const suffix of ["i", "u", "d"]) sql.exec(`DROP TRIGGER IF EXISTS "_cc_${table}_${suffix}"`);
  }
  for (const table of replicatedTables(sql)) {
    const quoted = table.replace(/'/g, "''");
    sql.exec(`CREATE TRIGGER IF NOT EXISTS "_cc_${table}_i" AFTER INSERT ON "${table}" BEGIN INSERT INTO _changelog (tbl, rid) VALUES ('${quoted}', NEW.rowid); END`);
    sql.exec(`CREATE TRIGGER IF NOT EXISTS "_cc_${table}_u" AFTER UPDATE ON "${table}" BEGIN INSERT INTO _changelog (tbl, rid) VALUES ('${quoted}', OLD.rowid); INSERT INTO _changelog (tbl, rid) SELECT '${quoted}', NEW.rowid WHERE NEW.rowid <> OLD.rowid; END`);
    sql.exec(`CREATE TRIGGER IF NOT EXISTS "_cc_${table}_d" AFTER DELETE ON "${table}" BEGIN INSERT INTO _changelog (tbl, rid) VALUES ('${quoted}', OLD.rowid); END`);
  }
}

/**
 * Replica schema: a replica only mirrors a primary that enforces every
 * constraint, and its first copy runs page by page while the primary keeps
 * writing, so a child row can arrive before its parent. Foreign keys are
 * always enforced in a Durable Object, so a replica's tables are rebuilt
 * without them (indexes kept). Only the triggers that maintain full-text
 * indexes stay (their shadow tables cannot be written directly); every other
 * trigger's effect arrives with the primary's rows. Idempotent.
 */
function prepareReplicaSchema(sql, storage) {
  storage.transactionSync(() => {
    sql.exec("PRAGMA defer_foreign_keys = ON");
    rebuildReplicaSchema(sql);
  });
}

function rebuildReplicaSchema(sql) {
  const virtual = virtualTables(sql);
  const keepTriggers = [];
  for (const { name, sql: body } of sql.exec("SELECT name, sql FROM sqlite_master WHERE type = 'trigger'").toArray()) {
    const maintainsSearch = virtual.some((table) => new RegExp(`\\b${table}\\b`).test(body ?? ""));
    if (maintainsSearch) keepTriggers.push(body);
    sql.exec(`DROP TRIGGER IF EXISTS "${name}"`);
  }
  // Primary-only tables are rebuilt too: they stay empty here, and no replica
  // table may hold a foreign key against a shipment.
  const present = new Set(sql.exec("SELECT name FROM sqlite_master WHERE type = 'table'").toArray().map((row) => row.name));
  const rebuild = [...replicatedTables(sql), ...PRIMARY_ONLY_TABLES.filter((table) => present.has(table))].filter((table) =>
    /REFERENCES/i.test(sql.exec("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", table).one().sql ?? ""),
  );
  // A rename re-checks every view, so the views are set aside while tables are rebuilt.
  const views = rebuild.length > 0 ? sql.exec("SELECT name, sql FROM sqlite_master WHERE type = 'view'").toArray() : [];
  for (const { name } of views) sql.exec(`DROP VIEW IF EXISTS "${name}"`);
  for (const table of rebuild) {
    const create = sql.exec("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", table).one().sql ?? "";
    const indexes = sql
      .exec("SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ? AND sql IS NOT NULL", table)
      .toArray()
      .map((row) => row.sql);
    const stripped = stripForeignKeys(create).replace(/^(\s*CREATE\s+TABLE\s+)("?)([A-Za-z0-9_]+)\2/i, `$1"${table}__replica"`);
    // Generated columns are listed by SELECT * but cannot be inserted.
    const columns = insertableColumns(sql, table)
      .map((column) => `"${column.name}"`)
      .join(", ");
    sql.exec(`DROP TABLE IF EXISTS "${table}__replica"`);
    sql.exec(stripped);
    sql.exec(`INSERT INTO "${table}__replica" (${columns}) SELECT ${columns} FROM "${table}"`);
    sql.exec(`DROP TABLE "${table}"`);
    sql.exec(`ALTER TABLE "${table}__replica" RENAME TO "${table}"`);
    for (const index of indexes) sql.exec(index);
  }
  for (const { sql: body } of views) sql.exec(body);
  for (const body of keepTriggers) sql.exec(body);
  // Rows of primary-only tables copied before they stopped being mirrored are never read here.
  for (const table of PRIMARY_ONLY_TABLES) if (present.has(table)) sql.exec(`DELETE FROM "${table}"`);
}

/** A CREATE TABLE statement without its foreign-key clauses. */
function stripForeignKeys(create) {
  const action = String.raw`(?:\s+(?:ON\s+(?:DELETE|UPDATE)\s+(?:CASCADE|SET\s+NULL|SET\s+DEFAULT|RESTRICT|NO\s+ACTION)|MATCH\s+\w+|NOT\s+DEFERRABLE(?:\s+INITIALLY\s+(?:DEFERRED|IMMEDIATE))?|DEFERRABLE(?:\s+INITIALLY\s+(?:DEFERRED|IMMEDIATE))?))*`;
  const reference = String.raw`REFERENCES\s+"?[A-Za-z0-9_]+"?\s*(?:\([^)]*\))?` + action;
  return create
    .replace(new RegExp(String.raw`,\s*(?:CONSTRAINT\s+\S+\s+)?FOREIGN\s+KEY\s*\([^)]*\)\s*` + reference, "gi"), "")
    .replace(new RegExp(reference, "gi"), "");
}

// The log keeps its newest entry when it is pruned, so its position never goes
// back (production SQLite refuses reads of `sqlite_sequence`).
function lastChange(sql) {
  return sql.exec("SELECT coalesce(max(seq), 0) AS seq FROM _changelog").one().seq;
}

/** The current state of every row changed in (from, to]: a row, or null when deleted. */
function changeSet(sql, from, to) {
  // Entries logged before a table became primary-only are not shipped.
  const touched = sql
    .exec("SELECT tbl, rid, max(seq) AS seq FROM _changelog WHERE seq > ? AND seq <= ? AND tbl NOT IN (SELECT value FROM json_each(?)) GROUP BY tbl, rid ORDER BY seq", from, to, JSON.stringify(PRIMARY_ONLY_TABLES))
    .toArray();
  const rows = touched.map(({ tbl, rid }) => ({ tbl, rid, row: sql.exec(`SELECT * FROM "${tbl}" WHERE rowid = ?`, rid).toArray()[0] ?? null }));
  return { from: from + 1, to, rows };
}

// table -> { names, blobs }: a deployment's schema is fixed for an isolate's life.
const tableColumns = new Map();

function columnsOf(sql, table) {
  if (!tableColumns.has(table)) {
    const list = sql.exec(`SELECT name, type, hidden FROM pragma_table_xinfo('${table}')`).toArray().filter((column) => column.hidden === 0);
    tableColumns.set(table, { names: new Set(list.map((column) => column.name)), blobs: new Set(list.filter((column) => /BLOB/i.test(column.type)).map((column) => column.name)) });
  }
  return tableColumns.get(table);
}

function sameValue(left, right) {
  if (left instanceof ArrayBuffer && right instanceof ArrayBuffer) {
    if (left.byteLength !== right.byteLength) return false;
    const a = new Uint8Array(left);
    const b = new Uint8Array(right);
    for (let index = 0; index < a.length; index += 1) if (a[index] !== b[index]) return false;
    return true;
  }
  return left === right;
}

/**
 * Make a replica's rows equal to the shipped state: deletes first, then
 * updates or inserts by rowid. An update writes only the columns whose value
 * changed, so SQLite touches only the indexes (and full-text triggers) of
 * those columns, and an unchanged row costs one lookup.
 */
function applyRows(storage, sql, rows) {
  storage.transactionSync(() => {
    sql.exec("PRAGMA defer_foreign_keys = ON");
    for (const { tbl, rid, row } of rows) if (row === null) sql.exec(`DELETE FROM "${tbl}" WHERE rowid = ?`, rid);
    for (const { tbl, rid, row } of rows) {
      if (row === null) continue;
      const { names, blobs } = columnsOf(sql, tbl);
      const keys = Object.keys(row).filter((key) => names.has(key));
      const values = keys.map((key) => (blobs.has(key) && Array.isArray(row[key]) ? new Uint8Array(row[key]).buffer : row[key]));
      const current = sql.exec(`SELECT * FROM "${tbl}" WHERE rowid = ?`, rid).toArray()[0];
      if (current) {
        const changed = keys.map((key, index) => [key, values[index]]).filter(([key, value]) => !sameValue(current[key], value));
        if (changed.length > 0) {
          sql.exec(`UPDATE "${tbl}" SET ${changed.map(([key]) => `"${key}" = ?`).join(", ")} WHERE rowid = ?`, ...changed.map(([, value]) => value), rid);
        }
      } else {
        sql.exec(`INSERT OR REPLACE INTO "${tbl}" (rowid${keys.map((key) => `, "${key}"`).join("")}) VALUES (?${keys.map(() => ", ?").join("")})`, rid, ...values);
      }
    }
  });
}

/**
 * The store's `EVENTS` binding. A store's outbox ids, schema jobs and function
 * executions exist only in its own SQLite, so its asynchronous work cannot go
 * through the shared queue (whose consumer reads D1). Messages are kept in
 * `_store_queue` and run by the store through the same Rust `queue` handler,
 * with the shared queue's retry policy (30 s delay, 5 attempts).
 */
class WorkerQueue {
  constructor(store) {
    this.store = store;
  }

  async send(body, options = {}) {
    return this.sendBatch([{ body, ...options }]);
  }

  async sendBatch(messages, options = {}) {
    const now = Date.now();
    for (const message of messages) {
      const delay = message.delaySeconds ?? options.delaySeconds ?? 0;
      this.store.sql.exec("INSERT INTO _store_queue (body, due_at_ms) VALUES (?, ?)", JSON.stringify(message.body), now + delay * 1000);
    }
    this.store.wake();
  }
}
Object.defineProperty(WorkerQueue, "name", { value: "WorkerQueue" });

/**
 * The store's `REALTIME` binding: the store serves its project's realtime
 * sockets itself, so a pulse or a forwarded upgrade reaches the store's own
 * `Realtime` instance instead of a separate object reading D1.
 */
class DurableObjectNamespace {
  constructor(store) {
    this.store = store;
  }

  idFromName(name) {
    return { name, toString: () => name };
  }

  idFromString(id) {
    return { name: id, toString: () => id };
  }

  get() {
    return { fetch: (input, init) => this.store.realtimeFetch(input instanceof Request ? input : new Request(input, init)) };
  }
}
Object.defineProperty(DurableObjectNamespace, "name", { value: "DurableObjectNamespace" });

const CRON_INTERVAL_MS = 60_000;
// The store queue's batch size.
const DRAIN_BATCH = 50;
const RETRY_DELAY_MS = 30_000;
const MAX_ATTEMPTS = 5;
const QUEUE_NAME = "fullboard-events-store";

/**
 * The project's store. `RustWorker` is the wasm entrypoint class, `Realtime`
 * the Rust realtime object class, and `migrations` the schema (a list, or a
 * function of `env` returning it); the Worker forwards a project's requests
 * and realtime upgrades here.
 */
export function projectStoreClass(RustWorker, migrations, Realtime = null, Base = Object) {
  return class ProjectStore extends Base {
    constructor(ctx, env) {
      super(ctx, env);
      this.ctx = ctx;
      this.storage = ctx.storage;
      this.sql = ctx.storage.sql;
      const schema = typeof migrations === "function" ? migrations(env) : migrations;
      profileRows = Math.max(0, Number(env._APP_STORE_SQL_PROFILE ?? 0) || 0);
      ctx.blockConcurrencyWhile(async () => {
        applyMigrations(this.storage, schema);
        this.sql.exec(
          "CREATE TABLE IF NOT EXISTS _store_queue (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, due_at_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0)",
        );
        this.sql.exec("CREATE TABLE IF NOT EXISTS _store_meta (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), project TEXT NOT NULL)");
        // A store woken by its alarm alone still knows its project.
        this.project = this.sql.exec("SELECT project FROM _store_meta").toArray()[0]?.project;
        this.sql.exec("CREATE TABLE IF NOT EXISTS _replica_state (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), applied_seq INTEGER NOT NULL)");
        this.sql.exec("CREATE TABLE IF NOT EXISTS _changelog (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT NOT NULL, rid INTEGER NOT NULL)");
        this.sql.exec("CREATE TABLE IF NOT EXISTS _replication (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), shipped_seq INTEGER NOT NULL)");
        if (this.isReplica()) prepareReplicaSchema(this.sql, this.storage);
        else installChangeCapture(this.sql);
        this.startSeq = lastChange(this.sql);
        this.bornAt = Date.now();
      });
      this.outboxCursor = 0;
      this.shared = env.PLATFORM;
      this.consoleFingerprint = null;
      const bindings = {
        PLATFORM: { value: new D1Database(this.storage) },
        EVENTS: { value: new WorkerQueue(this) },
        // The project's realtime object when it has one, else this store serves it.
        REALTIME: { value: env.PROJECT_REALTIME ? new RealtimeRoute(env.PROJECT_REALTIME) : new DurableObjectNamespace(this) },
      };
      // Functions call back into the API through the runtime gateway, like on D1.
      if (ctx.exports?.RuntimeGateway) {
        bindings.APPWRITE_RUNTIME_GATEWAY = { value: (origin, project) => ctx.exports.RuntimeGateway({ props: { origin, project } }) };
      }
      this.env = Object.create(env, bindings);
      this.lastCron = 0;
      this.realtime = Realtime ? new Realtime(ctx, this.env) : null;
      this.draining = null;
    }

    async fetch(request) {
      const url = new URL(request.url);
      const project = request.headers.get("x-fullboard-store-project");
      if (project) this.learn(project);
      if (url.hostname === INTERNAL_HOST) return this.internal(url.pathname, request);
      const upgrade = (request.headers.get("upgrade") ?? "").toLowerCase() === "websocket";
      if (upgrade || url.hostname === "realtime.internal") {
        const response = await this.realtimeFetch(request);
        await this.replicate();
        return response;
      }
      const forwarded = new Request(request);
      forwarded.headers.delete("x-fullboard-store-project");
      if (this.consoleRequest(forwarded, url)) await this.refreshConsole();
      const response = await RustWorker.prototype.fetch.call({ env: this.env, ctx: this.ctx }, forwarded);
      await this.replicate();
      this.ctx.waitUntil(this.ensureAlarm());
      if (response.status < 300 && request.method !== "GET" && request.method !== "HEAD") {
        this.ctx.waitUntil(this.syncProject().catch((error) => console.error(`Store project sync failed: ${error}`)));
      }
      return response;
    }

    // ---- RPC from the Worker (`runInWorker`): the Worker runs the handlers and
    // the object only executes its project's SQL and owns its queue and realtime.

    learn(project) {
      if (project && !this.project) {
        this.project = project;
        this.sql.exec("INSERT OR IGNORE INTO _store_meta (singleton, project) VALUES (1, ?)", project);
      }
    }

    /** Statements in order; `transactional` runs them as one D1 batch (all or none). */
    /**
     * `withSeq` (the Worker's `RemoteD1`) answers `{ results, seq }`: the log
     * position after these statements, which the Worker's later reads name.
     */
    async runSql(project, statements, transactional, withSeq = false) {
      this.learn(project);
      const before = lastChange(this.sql);
      const run = () => statements.map(({ query, params }) => new D1PreparedStatement(this.env.PLATFORM, query, params).execute());
      const results = transactional ? this.storage.transactionSync(run) : run();
      let replicaWaitMs = 0;
      this.publishOutbox();
      if (!this.alarmEnsured) {
        this.alarmEnsured = true;
        this.ctx.waitUntil(this.ensureAlarm());
      }
      if (lastChange(this.sql) !== before) {
        // The shared row (organization listings, routing) follows the store's
        // own project row, only when that row changed.
        const projectChanged = this.sql.exec("SELECT 1 FROM _changelog WHERE seq > ? AND tbl = 'platform_projects' LIMIT 1", before).toArray().length > 0;
        if (projectChanged) this.ctx.waitUntil(this.syncProject().catch((error) => console.error(`Store project sync failed: ${error}`)));
        const waiting = Date.now();
        await this.replicate();
        replicaWaitMs = Date.now() - waiting;
      }
      return withSeq ? { results, seq: lastChange(this.sql), replicas: this.activeReplicas(), waitMs: replicaWaitMs } : results;
    }

    /**
     * Claim the project's outbox rows nobody has published yet and queue one
     * wake per row, as `events::publish_project` does after a Worker request:
     * here it costs no round trip, and the Worker skips it for a store
     * (`_APP_STORE_PUBLISHES`). Rows left over (more than a few hundred at
     * once) are republished by the Cron recovery, as on D1.
     */
    publishOutbox() {
      if (!this.project) return;
      for (let round = 0; round < 5; round += 1) {
        const now = Date.now();
        const claimed = this.sql
          .exec(
            `UPDATE platform_outbox SET published_at_ms = ?2
             WHERE id IN (SELECT id FROM platform_outbox
                          WHERE project_id = ?1 AND id > ?3 AND dispatched_at IS NULL AND published_at_ms IS NULL
                          ORDER BY id LIMIT 100)
             RETURNING CAST(id AS TEXT) AS id`,
            this.project,
            now,
            this.outboxCursor,
          )
          .toArray();
        // Outbox ids only grow (AUTOINCREMENT, one writer), so the next claim
        // starts after this one instead of walking the queued backlog again.
        for (const { id } of claimed) this.outboxCursor = Math.max(this.outboxCursor, Number(id));
        for (const { id } of claimed) {
          this.sql.exec("INSERT INTO _store_queue (body, due_at_ms) VALUES (?, ?)", JSON.stringify({ id, schema: false }), now);
        }
        if (claimed.length > 0) this.wake();
        if (claimed.length < 100) return;
      }
    }

    // ---- Read replicas (docs/per-project-storage.md §7) ---------------------

    /** A store is a replica once it holds replica state, until it is wiped. */
    isReplica() {
      if (this.replicaRole) return true;
      this.replicaRole = this.sql.exec("SELECT count(*) AS n FROM _replica_state").one().n > 0;
      return this.replicaRole;
    }

    /** The most replicas this project may have (`_APP_STORE_READ_REPLICAS`, at most 32). */
    replicaMax() {
      return replicaLimits(this.env).max;
    }

    /**
     * The replicas shipped to: the active ones, which readers use, and the ones
     * still taking their first copy before they are advertised.
     */
    replicaCount() {
      const { min, max } = replicaLimits(this.env);
      if (max === 0) return 0;
      this.scale ??= this.loadScale(min, max);
      return Math.min(Math.max(this.scale.shipping, min), max);
    }

    /** The replicas readers are told to use. */
    activeReplicas() {
      const { min, max } = replicaLimits(this.env);
      if (max === 0) return 0;
      this.scale ??= this.loadScale(min, max);
      return Math.min(Math.max(this.scale.active, min), max);
    }

    loadScale(min, max) {
      this.sql.exec("CREATE TABLE IF NOT EXISTS _replica_scale (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), active INTEGER NOT NULL)");
      const stored = this.sql.exec("SELECT active FROM _replica_scale").toArray()[0]?.active;
      const active = Math.min(Math.max(stored ?? min, min), max);
      return { active, shipping: active, ready: new Set(), reads: [], lowSince: null, checkedAt: 0 };
    }

    /** A replica's reads since its last report, and whether it holds a full copy. */
    noteReplica(index, report) {
      if (!report || !this.scale) return;
      if (report.ready) this.scale.ready.add(index);
      if (report.reads > 0) this.scale.reads.push([Date.now(), report.reads]);
    }

    /**
     * Adjust the replica count to the read load: enough replicas for
     * `_APP_STORE_REPLICA_TARGET_RPS` reads a second each (with 50 % headroom),
     * between `_APP_STORE_REPLICAS_MIN` and the maximum. A new replica takes
     * its first copy before readers are told about it; the count goes down
     * only after a minute below it, and a retired replica is refused leases.
     */
    rescale() {
      const { min, max, target } = replicaLimits(this.env);
      if (max === 0) return;
      this.scale ??= this.loadScale(min, max);
      const scale = this.scale;
      const now = Date.now();
      if (now - scale.checkedAt < SCALE_CHECK_MS) return;
      scale.checkedAt = now;
      scale.reads = scale.reads.filter(([at]) => now - at <= SCALE_WINDOW_MS);
      const rate = scale.reads.reduce((sum, [, reads]) => sum + reads, 0) / (SCALE_WINDOW_MS / 1000);
      const desired = Math.min(Math.max(Math.ceil((rate * SCALE_HEADROOM) / target), min), max);
      if (desired > scale.shipping) scale.shipping = desired;
      let active = scale.active;
      if (desired > active) {
        scale.lowSince = null;
        while (active < scale.shipping && active < desired && scale.ready.has(active)) active += 1;
      } else if (desired < active) {
        scale.lowSince ??= now;
        if (now - scale.lowSince >= scaleDownAfter(this.env)) {
          active = desired;
          scale.shipping = desired;
          scale.lowSince = null;
          for (const index of [...scale.ready]) if (index >= desired) scale.ready.delete(index);
        }
      } else {
        scale.lowSince = null;
      }
      if (active !== scale.active) {
        scale.active = active;
        this.sql.exec("INSERT INTO _replica_scale (singleton, active) VALUES (1, ?) ON CONFLICT(singleton) DO UPDATE SET active = excluded.active", active);
        console.log(JSON.stringify({ event: "store_replicas", project: this.project, active, shipping: scale.shipping, reads_per_second: Math.round(rate) }));
      }
    }

    replicaStub(index) {
      return this.env.PROJECT_STORE.get(this.env.PROJECT_STORE.idFromName(`${this.project}#r${index}`));
    }

    /** A replica's read lease, in milliseconds (`_APP_STORE_REPLICA_LEASE_MS`). */
    leaseMs() {
      const configured = Number(this.env._APP_STORE_REPLICA_LEASE_MS ?? DEFAULT_LEASE_MS);
      return Number.isFinite(configured) ? Math.min(Math.max(configured, 50), 5_000) : DEFAULT_LEASE_MS;
    }

    /** Grant replica `index` a read lease until now + lease (primary clock), and remember it. */
    grant(index) {
      const until = Date.now() + this.leaseMs();
      this.leases ??= new Map();
      this.leases.set(index, Math.max(this.leases.get(index) ?? 0, until));
      return until;
    }

    /**
     * The latest lease replica `index` may still hold. A primary that just
     * started does not know the leases its previous run granted, so it treats
     * every replica as leased for one lease after it started.
     */
    leaseDeadline(index) {
      return Math.max(this.leases?.get(index) ?? 0, (this.bornAt ?? 0) + this.leaseMs());
    }

    /**
     * Ship the changes to every replica, each on its own chain (a replica slow
     * to make its write durable delays only itself; within a chain a later
     * shipment never overtakes an earlier one), and wait until each replica
     * either applied them or can no longer serve a read without them.
     *
     * Reads are linearizable through leases: a shipment that brings a replica
     * to the primary's position grants it a read lease, a replica serves a read
     * only within its lease (less a clock-skew margin) and otherwise renews it
     * from the primary first, and a write waits, per replica, for its shipment
     * or for the end of the last lease granted before the write — at most one
     * lease, however slow that replica is.
     */
    async replicate() {
      if (this.isReplica()) return;
      const count = this.replicaCount();
      const last = lastChange(this.sql);
      if (count === 0 || !this.project) {
        this.sql.exec("DELETE FROM _changelog WHERE seq < ?", last);
        return;
      }
      // A replica further behind than the kept log takes a full copy instead.
      if (last - (this.prunedAt ?? 0) >= 1000) {
        this.prunedAt = last;
        this.sql.exec("DELETE FROM _changelog WHERE seq <= ? AND seq < ?", last - CHANGELOG_KEPT, last);
      }
      this.rescale();
      // Session consistency (`_APP_STORE_CONSISTENCY = session`): a write does not
      // wait for its replicas; each client's reads name its own last write.
      if (sessionConsistency(this.env)) {
        // No write waits, so each replica's shipments go out at most every
        // SESSION_SHIP_MS, carrying every write since the last one: under write
        // load a replica gets ~20 shipments a second instead of one per write.
        this.shipTicks ??= new Set();
        for (let index = 0; index < count; index += 1) {
          if (this.shipTicks.has(index)) continue;
          this.shipTicks.add(index);
          setTimeout(() => {
            this.shipTicks.delete(index);
            this.shipTo(index, lastChange(this.sql)).catch(() => undefined);
          }, SESSION_SHIP_MS);
        }
        return;
      }
      // Leases granted before these changes were committed; later grants include
      // them. A replica no longer shipped to (scaled down) is only waited out.
      const deadlines = Array.from({ length: count }, (_, index) => this.leaseDeadline(index));
      const retired = [...(this.leases?.keys() ?? [])].filter((index) => index >= count);
      // A primary that just started may not know every replica its previous run leased.
      const startFence = (this.bornAt ?? 0) + this.leaseMs() - Date.now();
      const retiredWait = Math.max(0, startFence, ...retired.map((index) => this.leaseDeadline(index) - Date.now()));
      await Promise.all([
        retiredWait > 0 ? new Promise((resolve) => setTimeout(resolve, retiredWait)) : undefined,
        ...Array.from({ length: count }, async (_, index) => {
          // A failed shipment is not an application: the write then waits for the lease.
          const applied = this.shipTo(index, last).then(
            () => true,
            () => false,
          );
          const wait = deadlines[index] - Date.now();
          if (wait <= 0) return;
          let timer;
          const expired = new Promise((resolve) => (timer = setTimeout(() => resolve(true), wait)));
          if (!(await Promise.race([applied, expired]))) await expired;
          clearTimeout(timer);
        }),
      ]);
    }

    /**
     * The change set for (from, to], built once for every replica at the same
     * position (replicas in step share one object instead of sixteen copies).
     */
    shipment(from, to) {
      const cached = this.lastShipment;
      if (cached && cached.from === from && cached.to === to) return cached.changes;
      const changes = changeSet(this.sql, from, to);
      this.lastShipment = { from, to, changes };
      return changes;
    }

    shipTo(index, target) {
      // After a restart nothing is known of a replica: the next shipment starts
      // at the current position, and a replica behind it sees the gap and pulls.
      this.shipped ??= new Map();
      this.shipping ??= new Map();
      if (!this.shipped.has(index)) this.shipped.set(index, this.startSeq ?? 0);
      const run = (this.shipping.get(index) ?? Promise.resolve()).then(async () => {
        // A replica behind gets bounded shipments, one after the other; only a
        // shipment that reaches the primary's position grants a lease.
        while (this.shipped.get(index) < target) {
          const shipped = this.shipped.get(index);
          const last = lastChange(this.sql);
          const to = Math.min(last, shipped + SHIPMENT_MAX_ENTRIES);
          const lease = to === last ? this.grant(index) : 0;
          const report = await this.replicaStub(index).applyChanges(this.project, this.shipment(shipped, to), lease, index, this.activeReplicas());
          this.noteReplica(index, report);
          this.shipped.set(index, Math.max(this.shipped.get(index), to));
        }
      });
      this.shipping.set(
        index,
        run.catch((error) => console.error(`Replica ${index} of ${this.project}: ${error}`)),
      );
      return run;
    }

    /**
     * For a replica catching up: the rows changed after `seq` and, for a
     * numbered replica, a new read lease; null when the log no longer reaches
     * back (the replica takes a full copy).
     */
    async changesSince(project, seq, index, report) {
      this.learn(project);
      const replicas = this.activeReplicas();
      if (Number.isInteger(index)) {
        this.noteReplica(index, report);
        this.rescale();
        // A replica scaled away gets no lease, so writes stop waiting for it.
        if (index >= this.replicaCount()) return { retired: true, replicas };
      }
      const oldest = this.sql.exec("SELECT min(seq) AS seq FROM _changelog").one().seq;
      const last = lastChange(this.sql);
      const lease = Number.isInteger(index) ? this.grant(index) : 0;
      if (last <= seq) return { from: seq + 1, to: seq, rows: [], lease, replicas };
      if (oldest === null || oldest > seq + 1) return null;
      return { ...changeSet(this.sql, seq, last), lease, replicas };
    }

    /** For a new replica: one page of one table, after `rowid`, and the log position. */
    async snapshotPage(project, tableIndex, afterRowid) {
      this.learn(project);
      const tables = this.mirroredTables();
      const seq = lastChange(this.sql);
      // Empty tables are skipped here: most of a store's tables are empty, and a
      // call per table made a new replica's first copy cost the primary ~150 calls.
      for (let index = tableIndex, after = afterRowid; index < tables.length; index += 1, after = 0) {
        const rows = this.sql.exec(`SELECT rowid AS __rowid, * FROM "${tables[index]}" WHERE rowid > ? ORDER BY rowid LIMIT ${SNAPSHOT_PAGE_ROWS}`, after).toArray();
        if (rows.length > 0) return { done: false, tableIndex: index, table: tables[index], rows, seq };
      }
      return { done: true, seq };
    }

    /** The mirrored tables in foreign-key order; the schema is fixed for an object's life. */
    mirroredTables() {
      this.mirrored ??= replicatedTables(this.sql);
      return this.mirrored;
    }

    /** Apply a primary's shipment and take its lease (replica side). */
    async applyChanges(project, changes, lease = 0, index, replicas) {
      this.learn(project);
      if (Number.isInteger(index)) this.index = index;
      if (Number.isInteger(replicas)) this.replicas = replicas;
      // A replica shipped to again (scaled back up) serves again.
      this.retired = false;
      // Fault injection for the replica proof only: a replica slower than a lease.
      const delay = Number(this.env._APP_STORE_FAULT_APPLY_DELAY_MS ?? 0);
      if (delay > 0) await new Promise((resolve) => setTimeout(resolve, Math.min(delay, 10_000)));
      if (!this.isReplica() || this.appliedSeq() < 0) {
        // A replica still copying is not waited for: its first read waits for
        // the copy, which ends by catching up past this shipment.
        this.ctx.waitUntil(this.ensureReplica().catch((error) => console.error(`Replica copy failed: ${error}`)));
        return this.report(false);
      }
      // Session consistency: no write waits for this acknowledgement, so the
      // shipment is applied with the others of the next `applyInterval`. Each
      // applied batch holds every answer until it is durable (output gate), so
      // fewer, larger applies keep reads fast under write load.
      if (sessionConsistency(this.env)) {
        (this.pending ??= []).push({ changes, lease });
        this.flushTimer ??= setTimeout(() => this.flushPending(), applyInterval(this.env));
        return this.report(true);
      }
      const applied = this.appliedSeq();
      if (changes.from > applied + 1) {
        await this.catchUp();
        return this.report(true);
      }
      if (changes.to > applied) {
        applyRows(this.storage, this.sql, changes.rows);
        this.setApplied(changes.to);
      }
      // The lease covers the primary's position when it was granted, which
      // this replica now holds.
      this.takeLease(lease);
      return this.report(true);
    }

    /** Apply the shipments received since the last batch, in order, as one write. */
    flushPending() {
      clearTimeout(this.flushTimer);
      this.flushTimer = null;
      const pending = this.pending ?? [];
      this.pending = [];
      if (pending.length === 0 || !this.isReplica() || this.appliedSeq() < 0) return;
      const applied = this.appliedSeq();
      const latest = new Map();
      let to = applied;
      let lease = 0;
      let gap = false;
      for (const { changes, lease: granted } of pending) {
        if (changes.from > to + 1) {
          gap = true;
          break;
        }
        if (changes.to > to) {
          // A row changed by several shipments keeps its latest state only.
          for (const row of changes.rows) {
            const key = `${row.tbl}\u0000${row.rid}`;
            latest.delete(key);
            latest.set(key, row);
          }
          to = changes.to;
        }
        lease = Math.max(lease, granted);
      }
      if (latest.size > 0) applyRows(this.storage, this.sql, [...latest.values()]);
      if (to > applied) this.setApplied(to);
      this.takeLease(lease);
      if (gap) this.ctx.waitUntil(this.catchUp().catch((error) => console.error(`Replica catch-up failed: ${error}`)));
    }

    /** Reads served since the last report, for the primary's scaling. */
    report(ready) {
      const reads = this.reads ?? 0;
      this.reads = 0;
      return { ready, reads };
    }

    takeLease(until) {
      if (until > (this.leaseUntil ?? 0)) this.leaseUntil = until;
    }

    leased() {
      return Number.isInteger(this.index) && Date.now() < (this.leaseUntil ?? 0) - LEASE_SKEW_MS;
    }

    /** One renewal at a time: concurrent reads share it. */
    renew() {
      this.renewing ??= this.catchUp().finally(() => {
        this.renewing = null;
      });
      return this.renewing;
    }

    /** The primary's current log position (a session read whose bookmark was forgotten). */
    async position(project) {
      this.learn(project);
      return lastChange(this.sql);
    }

    /**
     * Read statements on a replica, once it has applied the primary's log up
     * to `minSeq` (the request's own writes, or its client's bookmark).
     * A replica behind waits briefly for the shipment on its way, then pulls.
     */
    /**
     * `withMeta` answers `{ results, replicas }`, the active replica count the
     * Worker picks from. A replica scaled away refuses the read
     * (`replica retired`), and the Worker reads on an active one.
     */
    async readSql(project, statements, minSeq = 0, index, withMeta = false, behindMs = null) {
      this.learn(project);
      if (Number.isInteger(index)) this.index = index;
      this.reads = (this.reads ?? 0) + 1;
      await this.ensureReplica();
      // A read whose bookmark is in a received but unapplied shipment applies it now.
      if (this.appliedSeq() < minSeq && this.pending?.length) this.flushPending();
      // `behindMs` (session consistency): a replica still behind the client's
      // bookmark after that long says so, and the Worker reads on the primary.
      if (this.appliedSeq() < minSeq && behindMs !== null) {
        // Still behind the client's bookmark: pull what is missing from the
        // primary (one light call) rather than sending the reads there.
        await this.reach(minSeq, behindMs, false);
        if (this.appliedSeq() < minSeq) await this.renew().catch(() => undefined);
        if (this.appliedSeq() < minSeq) return { behind: true };
      }
      if (this.appliedSeq() < minSeq) await this.reach(minSeq);
      if (!this.leased()) await this.renew();
      if (this.retired) throw new Error(`replica retired: ${this.replicas ?? 0}`);
      const results = statements.map(({ query, params }) => new D1PreparedStatement(this.env.PLATFORM, query, params).execute());
      return withMeta ? { results, replicas: this.replicas } : results;
    }

    async reach(seq, waitMs = FENCE_WAIT_MS, pull = true) {
      this.waiters ??= new Set();
      let waiter;
      const shipped = new Promise((resolve) => {
        waiter = { seq, resolve };
        this.waiters.add(waiter);
      });
      let timer;
      await Promise.race([shipped, new Promise((resolve) => (timer = setTimeout(resolve, waitMs)))]);
      clearTimeout(timer);
      this.waiters.delete(waiter);
      if (pull && this.appliedSeq() < seq) await this.catchUp();
    }

    setApplied(seq) {
      this.sql.exec("UPDATE _replica_state SET applied_seq = ?", seq);
      for (const waiter of this.waiters ?? []) {
        if (waiter.seq <= seq) {
          this.waiters.delete(waiter);
          waiter.resolve();
        }
      }
    }

    appliedSeq() {
      return this.sql.exec("SELECT applied_seq FROM _replica_state").toArray()[0]?.applied_seq ?? -1;
    }

    primaryStub() {
      return this.env.PROJECT_STORE.get(this.env.PROJECT_STORE.idFromName(this.project));
    }

    /** A replica copies the primary once, then only follows its shipments. */
    ensureReplica() {
      if (this.replicaReady) return this.replicaReady;
      this.replicaReady = (async () => {
        if (this.isReplica() && this.appliedSeq() >= 0) return;
        prepareReplicaSchema(this.sql, this.storage);
        await this.fullCopy();
      })().catch((error) => {
        this.replicaReady = null;
        throw error;
      });
      return this.replicaReady;
    }

    async fullCopy() {
      const primary = this.primaryStub();
      this.storage.transactionSync(() => {
        this.sql.exec("PRAGMA defer_foreign_keys = ON");
        for (const table of this.mirroredTables().reverse()) this.sql.exec(`DELETE FROM "${table}"`);
        this.sql.exec("DELETE FROM _replica_state");
        this.sql.exec("INSERT INTO _replica_state (singleton, applied_seq) VALUES (1, -1)");
      });
      let start = null;
      for (let tableIndex = 0, after = 0; ; ) {
        const page = await primary.snapshotPage(this.project, tableIndex, after);
        if (start === null) start = page.seq;
        if (page.done) break;
        tableIndex = page.tableIndex;
        after = page.rows[page.rows.length - 1].__rowid;
        applyRows(this.storage, this.sql, page.rows.map((row) => {
          const rid = row.__rowid;
          delete row.__rowid;
          return { tbl: page.table, rid, row };
        }));
      }
      this.setApplied(start);
      await this.catchUp();
    }

    async catchUp() {
      const changes = await this.primaryStub().changesSince(this.project, this.appliedSeq(), this.index, this.report(this.appliedSeq() >= 0));
      if (changes === null) return this.fullCopy();
      this.retired = changes.retired === true;
      if (Number.isInteger(changes.replicas)) this.replicas = changes.replicas;
      if (this.retired) return;
      // A shipment applied while this pull was on its way is newer: keep it.
      if (changes.to > this.appliedSeq()) {
        if (changes.rows.length > 0) applyRows(this.storage, this.sql, changes.rows);
        this.setApplied(changes.to);
      }
      this.takeLease(changes.lease ?? 0);
    }

    async runExec(project, query) {
      this.learn(project);
      return this.env.PLATFORM.exec(query);
    }

    async enqueue(project, messages) {
      this.learn(project);
      const now = Date.now();
      for (const message of messages) {
        this.sql.exec("INSERT INTO _store_queue (body, due_at_ms) VALUES (?, ?)", JSON.stringify(message.body), now + (message.delaySeconds ?? 0) * 1000);
      }
      this.wake();
    }

    async refreshConsoleFor(project) {
      this.learn(project);
      await this.refreshConsole();
      await this.replicate();
    }

    /**
     * Now and then from the Worker: the minute alarm (Cron) of a project whose
     * requests may all be served by replicas. The shared project row follows
     * the store's own row from `runSql`.
     */
    async afterRequest(project) {
      this.learn(project);
      await this.ensureAlarm();
    }

    /** A console session acting on this project: the console header or admin mode. */
    consoleRequest(request, url) {
      return (
        request.headers.get("x-appwrite-project") === "console" ||
        request.headers.get("x-appwrite-mode") === "admin" ||
        url.searchParams.get("mode") === "admin"
      );
    }

    /** Requests only the Worker sends (`store.internal`): adoption and wipe. */
    async internal(path, request) {
      const response = await this.internalRoute(path, request);
      if (path !== "/wipe") await this.replicate();
      return response;
    }

    async internalRoute(path, request) {
      if (path === "/adopt" && request.method === "POST") {
        const { project, tables } = await request.json();
        this.storage.transactionSync(() => {
          insertRows(this.sql, "platform_projects", project);
          for (const [table, rows] of Object.entries(tables)) insertRows(this.sql, table, rows);
        });
        return new Response(null, { status: 204 });
      }
      if (path === "/rows" && request.method === "POST") {
        const { table, rows } = await request.json();
        this.storage.transactionSync(() => insertRows(this.sql, table, rows, "OR IGNORE"));
        return new Response(null, { status: 204 });
      }
      if (path === "/finalize" && request.method === "POST") {
        // Copied events were dispatched (or dropped) on D1; the inserts' own
        // trigger events describe rows that already existed. Nothing replays.
        this.sql.exec("UPDATE platform_outbox SET dispatched_at = coalesce(dispatched_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))");
        this.sql.exec("DELETE FROM _store_queue");
        return new Response(null, { status: 204 });
      }
      if (path === "/wipe" && request.method === "POST") {
        await this.storage.deleteAlarm();
        await this.storage.deleteAll();
        this.replicaRole = false;
        this.outboxCursor = 0;
        this.shipped = null;
        this.lastShipment = null;
        this.leases = null;
        this.leaseUntil = 0;
        this.bornAt = Date.now();
        this.shipping = null;
        this.startSeq = 0;
        return new Response(null, { status: 204 });
      }
      return new Response("Not found", { status: 404 });
    }

    /**
     * The console identity rows the admin grant and the console session read
     * (`project::GRANTED`, `session::resolve`), copied from D1 for this
     * project's organization, rewritten only when they changed.
     */
    async refreshConsole() {
      if (!this.project) return;
      const team = this.sql
        .exec("SELECT coalesce(json_extract(project_metadata, '$.teamId'), '') AS team FROM platform_projects WHERE id = ?", this.project)
        .toArray()[0]?.team;
      if (!team) return;
      const members = "SELECT user_id FROM platform_memberships WHERE project_id = 'console' AND team_id = ?1";
      const [projects, teams, memberships, users, sessions] = await this.shared.batch([
        this.shared.prepare("SELECT * FROM platform_projects WHERE id = 'console'"),
        this.shared.prepare("SELECT * FROM platform_teams WHERE project_id = 'console' AND id = ?1").bind(team),
        this.shared.prepare("SELECT * FROM platform_memberships WHERE project_id = 'console' AND team_id = ?1").bind(team),
        this.shared.prepare(`SELECT * FROM platform_users WHERE project_id = 'console' AND id IN (${members})`).bind(team),
        this.shared.prepare(
          `SELECT * FROM platform_sessions WHERE project_id = 'console' AND user_id IN (${members}) AND expires_at_ms >= ?2`,
        ).bind(team, Date.now()),
      ]);
      const rows = { platform_projects: projects.results, platform_teams: teams.results, platform_users: users.results, platform_memberships: memberships.results, platform_sessions: sessions.results };
      const fingerprint = JSON.stringify(rows);
      if (fingerprint === this.consoleFingerprint) return;
      this.storage.transactionSync(() => {
        for (const table of [...CONSOLE_TABLES].reverse()) {
          this.sql.exec(`DELETE FROM "${table}" WHERE ${table === "platform_projects" ? "id" : "project_id"} = 'console'`);
        }
        for (const table of CONSOLE_TABLES) insertRows(this.sql, table, rows[table]);
      });
      this.consoleFingerprint = fingerprint;
    }

    /** Keep the shared row (organization listings, routing) equal to the store's. */
    async syncProject() {
      if (!this.project) return;
      const row = this.sql.exec("SELECT * FROM platform_projects WHERE id = ?", this.project).toArray()[0];
      if (!row) return;
      const columns = insertableColumns(this.sql, "platform_projects")
        .map((column) => column.name)
        .filter((name) => name !== "id" && name !== "storage" && name in row);
      await this.shared
        .prepare(`UPDATE platform_projects SET ${columns.map((name, index) => `"${name}" = ?${index + 2}`).join(", ")} WHERE id = ?1`)
        .bind(this.project, ...columns.map((name) => (row[name] instanceof ArrayBuffer ? new Uint8Array(row[name]) : row[name])))
        .run();
    }

    realtimeFetch(request) {
      if (!this.realtime) return new Response("Realtime is not served by this store", { status: 501 });
      return this.realtime.fetch(request);
    }

    // Every entry point that may write ships its changes to the read replicas.
    async webSocketMessage(ws, message) {
      await this.realtime?.webSocketMessage(ws, message);
      await this.replicate();
    }

    async webSocketClose(ws, code, reason, clean) {
      await this.realtime?.webSocketClose(ws, code, reason, clean);
      await this.replicate();
    }

    async webSocketError(ws, error) {
      await this.realtime?.webSocketError(ws, error);
      await this.replicate();
    }

    async alarm(info) {
      // A replica serves reads only: its primary runs the store's queue and Cron.
      // Running them on every replica multiplied the per-minute work by the replica
      // count, with or without traffic, so a replica drops any alarm it still holds.
      if (this.isReplica()) {
        await this.storage.deleteAlarm();
        return;
      }
      if (this.realtime?.alarm) await this.realtime.alarm(info);
      await this.replicate();
      await this.drain();
      await this.cron();
      await this.scheduleAlarm();
    }

    /**
     * The Cron matrix for this store, once a minute: the shared Cron Trigger only
     * sees D1, so retention, schedules, webhook delivery, scheduled messages and
     * the other periodic tasks of a store project run here, through the same
     * Rust `scheduled` handler.
     */
    async cron() {
      if (Date.now() - this.lastCron < CRON_INTERVAL_MS) return;
      this.lastCron = Date.now();
      try {
        await RustWorker.prototype.scheduled.call(
          { env: this.env, ctx: this.ctx },
          { cron: "* * * * *", scheduledTime: this.lastCron, noRetry() {} },
        );
      } catch (error) {
        console.error(`Store Cron failed: ${error}`);
      }
      await this.replicate();
    }

    /** One alarm serves realtime re-authentication, queued work and the Cron. */
    async scheduleAlarm() {
      if (this.isReplica()) return;
      const candidates = [this.lastCron + CRON_INTERVAL_MS];
      const queued = this.sql.exec("SELECT min(due_at_ms) AS at FROM _store_queue").one().at;
      if (queued !== null) candidates.push(queued);
      const current = await this.storage.getAlarm();
      if (current !== null && current > Date.now()) candidates.push(current);
      await this.storage.setAlarm(Math.max(Date.now() + 1000, Math.min(...candidates)));
    }

    /** A store with a project keeps its minute alarm (Cron) running. */
    async ensureAlarm() {
      if (this.isReplica()) return;
      if ((await this.storage.getAlarm()) === null) await this.storage.setAlarm(Date.now() + CRON_INTERVAL_MS);
    }

    /**
     * Run due messages now and keep an alarm for the next one. Messages that
     * arrive while a drain runs join its next batch (up to `DRAIN_BATCH`). A
     * drain is not delayed to gather more: a schema job finishing after the
     * next schema request began made that request fail on its revision check.
     */
    wake() {
      this.ctx.waitUntil(this.drain());
    }

    async drain() {
      // A drain stuck for a minute is replaced, so the queue never stops for good.
      if (this.draining && Date.now() - this.drainStarted < 60_000) return this.draining;
      this.drainStarted = Date.now();
      this.draining = (async () => {
        try {
          for (;;) {
            const due = this.sql.exec(`SELECT id, body, attempts FROM _store_queue WHERE due_at_ms <= ? ORDER BY id LIMIT ${DRAIN_BATCH}`, Date.now()).toArray();
            if (due.length === 0) break;
            await this.runBatch(due);
            await this.replicate();
          }
          const next = this.sql.exec("SELECT min(due_at_ms) AS at FROM _store_queue").one().at;
          if (next !== null) {
            const current = await this.storage.getAlarm();
            if (current === null || next < current) await this.storage.setAlarm(next);
          }
        } finally {
          this.draining = null;
        }
      })();
      return this.draining;
    }

    /** One batch through the Rust consumer, settling each row as it acks or retries. */
    async runBatch(rows) {
      const outcome = new Map(rows.map((row) => [row.id, "retry"]));
      const messages = rows.map((row) => ({
        id: String(row.id),
        timestamp: new Date(),
        body: JSON.parse(row.body),
        attempts: row.attempts + 1,
        ack: () => outcome.set(row.id, "ack"),
        retry: () => outcome.set(row.id, "retry"),
      }));
      const batch = {
        queue: QUEUE_NAME,
        messages,
        ackAll: () => rows.forEach((row) => outcome.set(row.id, "ack")),
        retryAll: () => rows.forEach((row) => outcome.set(row.id, "retry")),
      };
      try {
        await RustWorker.prototype.queue.call({ env: this.env, ctx: this.ctx }, batch);
      } catch (error) {
        console.error(`Store queue batch failed: ${error}`);
      }
      const now = Date.now();
      for (const row of rows) {
        if (outcome.get(row.id) === "ack" || row.attempts + 1 >= MAX_ATTEMPTS) {
          if (outcome.get(row.id) !== "ack") console.error(`Store queue message ${row.id} dropped after ${MAX_ATTEMPTS} attempts`);
          this.sql.exec("DELETE FROM _store_queue WHERE id = ?", row.id);
        } else {
          this.sql.exec("UPDATE _store_queue SET attempts = attempts + 1, due_at_ms = ? WHERE id = ?", now + RETRY_DELAY_MS, row.id);
        }
      }
    }
  };
}

// Every isolate's routing set must see a state change before the next step.
// With routing caches off (`_APP_STORE_ROUTING_TTL_MS = 0`) nothing needs to drain.
const drainMs = (env) => (routingTtl(env) === 0 ? 0 : routingTtl(env) + 10_000);
const MIGRATION_CHUNK = 500;
// Their subtrees are deleted first when D1 is cleaned, so the delete triggers'
// events find no webhook or function to deliver to.
const CLEAN_FIRST = ["platform_webhooks", "platform_compute_resources"];

/**
 * The project tables to move, parents before children (foreign keys), without
 * FTS virtual and shadow tables (their triggers rebuild them from base rows),
 * the project row itself (copied first) and the migration ledger.
 */
let migrationPlan = null;

async function copyableTables(env) {
  if (migrationPlan) return migrationPlan;
  // Three statements: on Cloudflare one round trip per table took longer than a
  // Cron step's budget, so the copy never started.
  const [tablesResult, projectColumns, foreignKeys] = await env.PLATFORM.batch([
    env.PLATFORM.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name LIKE 'platform_%'"),
    env.PLATFORM.prepare(
      "SELECT m.name FROM sqlite_master m, pragma_table_info(m.name) c WHERE m.type = 'table' AND m.name LIKE 'platform_%' AND c.name = 'project_id'",
    ),
    env.PLATFORM.prepare(
      `SELECT m.name AS child, f."table" AS parent, f."from" AS child_column, f."to" AS parent_column
       FROM sqlite_master m, pragma_foreign_key_list(m.name) f
       WHERE m.type = 'table' AND m.name LIKE 'platform_%'`,
    ),
  ]);
  const tables = tablesResult.results;
  const withProject = new Set(projectColumns.results.map((row) => row.name));
  const virtual = tables.filter((table) => /^CREATE VIRTUAL/i.test(table.sql ?? "")).map((table) => table.name);
  const shadow = (name) => virtual.includes(name) || virtual.some((parent) => name.startsWith(`${parent}_`));
  const base = tables
    .map((table) => table.name)
    .filter((name) => withProject.has(name) && !shadow(name) && name !== "platform_projects" && name !== "platform_store_migrations");
  const parents = new Map(base.map((name) => [name, []]));
  const dependents = [];
  for (const key of foreignKeys.results) {
    if (base.includes(key.child)) {
      if (key.parent !== key.child && base.includes(key.parent)) parents.get(key.child).push(key.parent);
    } else if (!withProject.has(key.child) && !shadow(key.child) && base.includes(key.parent) && !dependents.some((entry) => entry.table === key.child)) {
      // Tables without `project_id` that hang off a project table (an upload's
      // parts, an outbox row's delivery log and ACL, operator and schedule
      // claims): copied after their parent through the key, deleted before it.
      dependents.push({ table: key.child, parent: key.parent, column: key.child_column, parentColumn: key.parent_column ?? "rowid" });
    }
  }
  const ordered = [];
  const visiting = new Set();
  const visit = (name) => {
    if (ordered.includes(name) || visiting.has(name)) return;
    visiting.add(name);
    for (const parent of parents.get(name) ?? []) visit(parent);
    visiting.delete(name);
    ordered.push(name);
  };
  for (const name of [...base].sort()) visit(name);
  migrationPlan = { ordered, parents, dependents };
  return migrationPlan;
}

/**
 * The indexes of `steps` ({ table, filter }) that hold rows of the project, in
 * one statement: a move skips the empty tables (most of them) instead of
 * reading each one.
 */
async function presentSteps(env, project, steps) {
  const present = new Set();
  // One row, one EXISTS column per table: D1 rejects long compound SELECTs, and
  // a result keeps under its 100-column limit in chunks of 50.
  for (let start = 0; start < steps.length; start += 50) {
    const slice = steps.slice(start, start + 50);
    const sql = `SELECT ${slice.map((step, offset) => `EXISTS (SELECT 1 FROM "${step.table}" WHERE ${step.filter}) AS s${start + offset}`).join(", ")}`;
    const row = await env.PLATFORM.prepare(sql).bind(project).first();
    for (const [name, value] of Object.entries(row ?? {})) if (value) present.add(Number(name.slice(1)));
  }
  return present;
}

/** The rows of a dependent table that belong to the project, through its parent. */
function dependentFilter(dependent) {
  return `"${dependent.column}" IN (SELECT "${dependent.parentColumn}" FROM "${dependent.parent}" WHERE project_id = ?1)`;
}

/**
 * D1 deletion order: the webhook and function subtrees first (children before
 * parents), so the delete triggers' events find nothing to deliver to, then the
 * other tables children first, and the outbox last.
 */
function cleaningOrder({ ordered, parents }) {
  const reversed = [...ordered].reverse();
  const descends = (name, root) => name === root || (parents.get(name) ?? []).some((parent) => descends(parent, root));
  const first = reversed.filter((name) => CLEAN_FIRST.some((root) => descends(name, root)));
  const rest = reversed.filter((name) => !first.includes(name) && name !== "platform_outbox");
  return [...first, ...rest, ...(ordered.includes("platform_outbox") ? ["platform_outbox"] : [])];
}

/**
 * One Cron step of the queued store migrations (`platform_store_migrations`),
 * within `budgetMs`. A failure before the switch wipes the partial store and
 * leaves the project on D1; the 503 window ends with the `failed` state.
 */
export async function migrateStores(env, budgetMs = 20_000) {
  if (!env.PROJECT_STORE) return;
  const deadline = Date.now() + budgetMs;
  // Steps of the open moves, oldest first, until the budget is spent or every
  // open move waits for its drain.
  for (let steps = 0; steps < 1000 && Date.now() < deadline; steps += 1) {
    if (!(await migrateStep(env, deadline))) return;
  }
}

/** One step of the oldest open move; false when there is nothing to do now. */
async function migrateStep(env, deadline) {
  const job = await env.PLATFORM.prepare(
    "SELECT * FROM platform_store_migrations WHERE state NOT IN ('done', 'failed') ORDER BY updated_at_ms LIMIT 1",
  ).first();
  if (!job) return false;
  const project = job.project_id;
  const save = (fields) => {
    const names = Object.keys(fields);
    return env.PLATFORM.prepare(
      `UPDATE platform_store_migrations SET ${names.map((name, index) => `${name} = ?${index + 2}`).join(", ")}, updated_at_ms = ?${names.length + 2} WHERE project_id = ?1`,
    )
      .bind(project, ...Object.values(fields), Date.now())
      .run();
  };
  const store = (path, body) =>
    storeStub(env, project).fetch(
      new Request(`https://${INTERNAL_HOST}${path}`, {
        method: "POST",
        headers: { "x-fullboard-store-project": project, "content-type": "application/json" },
        body: JSON.stringify(body ?? {}),
      }),
    );
  try {
    const now = Date.now();
    if (job.state === "queued") {
      const row = await env.PLATFORM.prepare("SELECT storage FROM platform_projects WHERE id = ?1").bind(project).first();
      if (!row || row.storage !== "d1") throw new Error(`project ${project} is not a D1 project`);
      await save({ state: "draining", state_since_ms: now });
      remember(project, "migrating");
      return true;
    }
    if (job.state === "draining") {
      if (now - job.state_since_ms < drainMs(env)) return false;
      const projectRow = (await env.PLATFORM.prepare("SELECT * FROM platform_projects WHERE id = ?1").bind(project).all()).results;
      const response = await store("/rows", { table: "platform_projects", rows: projectRow });
      if (!response.ok) throw new Error(`project row copy: ${response.status} ${await response.text()}`);
      await save({ state: "copying", state_since_ms: now, table_index: 0, cursor_rowid: 0 });
      return true;
    }
    const plan = await copyableTables(env);
    const tables = plan.ordered;
    if (job.state === "copying") {
      let { table_index: index, cursor_rowid: cursor, copied_rows: copied } = job;
      const steps = [
        ...tables.map((table) => ({ table, filter: "project_id = ?1" })),
        ...plan.dependents.map((dependent) => ({ table: dependent.table, filter: dependentFilter(dependent) })),
      ];
      const present = await presentSteps(env, project, steps);
      while (index < steps.length && Date.now() < deadline) {
        if (!present.has(index)) {
          index += 1;
          cursor = 0;
          continue;
        }
        const { table, filter } = steps[index];
        const rows = (
          await env.PLATFORM.prepare(`SELECT rowid AS __rowid, * FROM "${table}" WHERE ${filter} AND rowid > ?2 ORDER BY rowid LIMIT ${MIGRATION_CHUNK}`)
            .bind(project, cursor)
            .all()
        ).results;
        if (rows.length === 0) {
          index += 1;
          cursor = 0;
        } else {
          cursor = rows[rows.length - 1].__rowid;
          for (const row of rows) delete row.__rowid;
          const response = await store("/rows", { table, rows });
          if (!response.ok) throw new Error(`${table} copy: ${response.status} ${await response.text()}`);
          copied += rows.length;
        }
        await save({ table_index: index, cursor_rowid: cursor, copied_rows: copied });
      }
      if (index < steps.length) return true;
      const finalized = await store("/finalize");
      if (!finalized.ok) throw new Error(`finalize: ${finalized.status}`);
      await env.PLATFORM.batch([
        env.PLATFORM.prepare("UPDATE platform_projects SET storage = 'store' WHERE id = ?1").bind(project),
        env.PLATFORM.prepare("UPDATE platform_store_migrations SET state = 'switching', state_since_ms = ?2, updated_at_ms = ?2 WHERE project_id = ?1").bind(project, Date.now()),
      ]);
      remember(project, "store");
      return true;
    }
    if (job.state === "switching") {
      if (now - job.state_since_ms < drainMs(env)) return false;
      await save({ state: "cleaning", table_index: 0, cursor_rowid: 0 });
      return true;
    }
    if (job.state === "cleaning") {
      const order = [
        ...plan.dependents.map((dependent) => ({ table: dependent.table, filter: dependentFilter(dependent) })),
        ...cleaningOrder(plan).map((table) => ({ table, filter: "project_id = ?1" })),
      ];
      let index = job.table_index;
      const present = await presentSteps(env, project, order);
      // Delete triggers can add outbox rows while the other tables are cleaned.
      present.add(order.length - 1);
      while (index < order.length && Date.now() < deadline) {
        if (!present.has(index)) {
          index += 1;
          continue;
        }
        const { table, filter } = order[index];
        const result = await env.PLATFORM.prepare(
          `DELETE FROM "${table}" WHERE rowid IN (SELECT rowid FROM "${table}" WHERE ${filter} LIMIT ${MIGRATION_CHUNK})`,
        )
          .bind(project)
          .run();
        if ((result.meta?.changes ?? 0) === 0) index += 1;
        await save({ table_index: index });
      }
      if (index >= order.length) await save({ state: "done" });
      return true;
    }
    return false;
  } catch (error) {
    console.error(`Store migration of ${project} failed: ${error}`);
    if (job.state !== "switching" && job.state !== "cleaning") {
      await store("/wipe").catch(() => undefined);
      await save({ state: "failed", error: String(error).slice(0, 1000) });
      storeSet.delete(project);
    } else {
      await save({ error: String(error).slice(0, 1000) });
    }
    return false;
  }
}

// ---- Worker execution (docs/per-project-storage.md §6) ---------------------
//
// A store project's request runs the Rust handlers in the stateless Worker,
// which Cloudflare scales out on its own; only its SQL reaches the project's
// object, over Durable Object RPC. The object stays the single writer of the
// project's SQLite but spends a statement's time per call instead of a whole
// request's handler time.

let rpcErrorsLogged = 0;

/**
 * A store call that fails: a saturated object (its request queue is full)
 * becomes the D1 overload error the Rust code answers with 503 and
 * `Retry-After`; anything else keeps its message. The first failures of an
 * isolate are logged, so production shows the cause behind a 5xx.
 */
async function storeCall(call) {
  try {
    return await call();
  } catch (error) {
    const message = String(error?.message ?? error);
    if (rpcErrorsLogged < 20) {
      rpcErrorsLogged += 1;
      console.error(`Store RPC failed: ${message.slice(0, 300)}`);
    }
    if (/overloaded|too many requests|queue/i.test(message) && !/constraint/i.test(message)) {
      throw d1Error(`D1 DB is overloaded (project store): ${message}`);
    }
    throw d1Error(error);
  }
}

class RemoteStatement {
  constructor(database, query, params = []) {
    this.database = database;
    this.query = query;
    this.params = params;
  }

  bind(...values) {
    return new RemoteStatement(this.database, this.query, values.map(bindable));
  }

  wire() {
    return { query: this.query, params: this.params };
  }

  async execute() {
    const replica = this.database.reading && readOnly(this.query);
    const [result] = await this.database.counted(replica, () =>
      replica ? this.database.read([this.wire()]) : this.database.write([this.wire()], false),
    );
    return result;
  }

  async all() {
    return this.execute();
  }

  async run() {
    return this.execute();
  }

  async first(column) {
    const [row] = (await this.execute()).results;
    if (row === undefined) return null;
    if (column === undefined || column === null) return row;
    if (!(column in row)) throw new Error(`D1_COLUMN_NOTFOUND: Column not found (${column})`);
    return row[column];
  }

  async raw(options = {}) {
    const result = await this.execute();
    const columns = result.results.length > 0 ? Object.keys(result.results[0]) : [];
    const rows = result.results.map((row) => columns.map((column) => row[column]));
    return options.columnNames ? [columns, ...rows] : rows;
  }
}

// project -> the active replica count the store last reported to this isolate.
const knownReplicas = new Map();

/**
 * A statement a read replica may run: a SELECT (or WITH … SELECT) naming no
 * write keyword and no primary-only table. Anything else, including a write
 * inside a GET request (an access record, a list-cache entry), goes to the
 * primary.
 */
function readOnly(query) {
  return (
    /^\s*(SELECT|WITH)\b/i.test(query) &&
    !/\b(INSERT|UPDATE|DELETE|REPLACE|UPSERT|CREATE|DROP|ALTER|PRAGMA)\b/i.test(query) &&
    !NAMES_PRIMARY_ONLY.test(query)
  );
}

export class RemoteD1 {
  /** `env` set: read-only statements go to the project's read replicas. */
  constructor(stub, project, env = null) {
    this.stub = stub;
    this.project = project;
    this.env = env;
    this.reading = env !== null && replicaLimits(env).max > 0;
    this.chosen = null;
    // Calls and milliseconds per target, for `_APP_STORE_TIMING`.
    this.calls = { primary: 0, primaryMs: 0, primaryRows: 0, replicaWaitMs: 0, replica: 0, replicaMs: 0, replicaRows: 0 };
    this.seq = 0;
  }

  /**
   * The log position this request's reads name: its own writes and, under
   * session consistency, its client's bookmark (fetched once, on the first
   * replica read). Under strict consistency answered writes need no position:
   * a replica reads only under a lease no answered write outlives.
   */
  async seen() {
    if (!this.bookmarks) return this.seq;
    this.floor ??= (async () => {
      const positions = await Promise.all(this.bookmarks.map(({ stub, keys }) => stub.position(keys)));
      // A bookmark object restarted lately may have forgotten this client: read
      // at the primary's position instead.
      if (positions.some((seq) => seq === null)) return this.stub.position(this.project);
      return Math.max(0, ...positions);
    })();
    return Math.max(this.seq, await this.floor);
  }

  /** Under session consistency, the request's writes become its client's bookmark before it answers. */
  async rememberWrites(groups = this.bookmarks) {
    if (!groups || this.seq === 0) return;
    await Promise.all(groups.map(({ stub, keys }) => stub.remember(keys, this.seq)));
  }

  async write(statements, transactional) {
    const { results, seq, replicas, waitMs } = await this.stub.runSql(this.project, statements, transactional, true);
    this.calls.replicaWaitMs += waitMs ?? 0;
    this.seq = Math.max(this.seq, seq);
    this.learnReplicas(replicas);
    return results;
  }

  learnReplicas(count) {
    if (Number.isInteger(count) && count > 0) knownReplicas.set(this.project, count);
  }

  /** One replica per request (its lease serves every read of the request), among the active ones. */
  replica() {
    if (!this.chosen) {
      const { min, max } = replicaLimits(this.env);
      const count = Math.min(Math.max(knownReplicas.get(this.project) ?? min, 1), max);
      this.chosen = this.replicaAt(Math.floor(Math.random() * count));
    }
    return this.chosen;
  }

  replicaAt(index) {
    return { index, stub: this.env.PROJECT_STORE.get(this.env.PROJECT_STORE.idFromName(`${this.project}#r${index}`)) };
  }

  async read(statements) {
    for (let attempt = 0; ; attempt += 1) {
      // Replica 0 is never scaled away (at least one replica stays): the last try.
      if (attempt === 2) this.chosen = this.replicaAt(0);
      const { index, stub } = this.replica();
      try {
        const behindMs = this.bookmarks ? SESSION_BEHIND_MS : null;
        const answer = await stub.readSql(this.project, statements, await this.seen(), index, true, behindMs);
        // A replica behind this client's bookmark: the primary has its writes.
        if (answer.behind) return this.write(statements, false);
        this.learnReplicas(answer.replicas);
        return answer.results;
      } catch (error) {
        // A replica scaled away names the active count: read on one of those.
        const retired = /replica retired: (\d+)/.exec(String(error?.message ?? error));
        if (!retired || attempt >= 2) throw error;
        this.learnReplicas(Number(retired[1]));
        this.chosen = null;
      }
    }
  }

  async counted(replica, call) {
    const started = Date.now();
    const target = replica ? "replica" : "primary";
    try {
      const results = await storeCall(call);
      for (const result of Array.isArray(results) ? results : []) this.calls[`${target}Rows`] += result?.meta?.rows_read ?? 0;
      return results;
    } finally {
      this.calls[target] += 1;
      this.calls[`${target}Ms`] += Date.now() - started;
    }
  }

  prepare(query) {
    return new RemoteStatement(this, query);
  }

  /** One RPC, one transaction in the store: all statements or none, like D1. */
  async batch(statements) {
    const wired = statements.map((statement) => statement.wire());
    if (this.reading && statements.every((statement) => readOnly(statement.query))) {
      return this.counted(true, () => this.read(wired));
    }
    return this.counted(false, () => this.write(wired, true));
  }

  async exec(query) {
    return this.stub.runExec(this.project, query);
  }

  async dump() {
    throw new Error("D1 dump is not available for a project store");
  }

  withSession() {
    return this;
  }
}
Object.defineProperty(RemoteD1, "name", { value: "D1Database" });

/** `EVENTS` for a store project: messages go to the store's own queue. */
export class RemoteQueue {
  constructor(stub, project) {
    this.stub = stub;
    this.project = project;
  }

  async send(body, options = {}) {
    return this.sendBatch([{ body, ...options }]);
  }

  async sendBatch(messages, options = {}) {
    await this.stub.enqueue(
      this.project,
      messages.map((message) => ({ body: message.body, delaySeconds: message.delaySeconds ?? options.delaySeconds ?? 0 })),
    );
  }
}
Object.defineProperty(RemoteQueue, "name", { value: "WorkerQueue" });

/** `REALTIME` for a store project: the store object serves its realtime. */
export class RemoteRealtime {
  constructor(stub) {
    this.stub = stub;
  }

  idFromName(name) {
    return { name, toString: () => name };
  }

  idFromString(id) {
    return { name: id, toString: () => id };
  }

  get() {
    return { fetch: (input, init) => this.stub.fetch(input instanceof Request ? input : new Request(input, init)) };
  }
}
Object.defineProperty(RemoteRealtime, "name", { value: "DurableObjectNamespace" });

/**
 * `REALTIME` for a store project when the project's realtime has its own
 * object (`PROJECT_REALTIME`): the sockets, their per-event authorization and
 * their storage leave the store's single writer, as `REALTIME` does on D1.
 * Requests carry the project in the router-only header.
 */
export class RealtimeRoute {
  constructor(namespace) {
    this.namespace = namespace;
  }

  idFromName(name) {
    return { name, toString: () => name };
  }

  idFromString(id) {
    return { name: id, toString: () => id };
  }

  get(id) {
    const project = id.name;
    const stub = this.namespace.get(this.namespace.idFromName(project));
    return {
      fetch: (input, init) => {
        const request = new Request(input instanceof Request ? input : new Request(input, init));
        request.headers.set("x-fullboard-store-project", project);
        return stub.fetch(request);
      },
    };
  }
}
Object.defineProperty(RealtimeRoute, "name", { value: "DurableObjectNamespace" });

/** The project's `REALTIME` binding: its own realtime object, or the store's (no `PROJECT_REALTIME`). */
function realtimeBinding(env, stub) {
  return env.PROJECT_REALTIME ? new RealtimeRoute(env.PROJECT_REALTIME) : new RemoteRealtime(stub);
}

const REALTIME_PROJECT_KEY = "__fullboard_project";

/**
 * A store project's realtime object: the Rust `Realtime` class with the
 * project's store as `PLATFORM` (reads on a replica, writes and the event
 * tables on the primary) and the store's queue as `EVENTS`.
 */
export function projectRealtimeClass(Realtime, Base = Object) {
  return class ProjectRealtime extends Base {
    constructor(ctx, env) {
      super(ctx, env);
      this.ctx = ctx;
      this.baseEnv = env;
      this.inner = null;
      // A socket that wakes this object after hibernation finds its project here.
      ctx.blockConcurrencyWhile(async () => {
        const project = await ctx.storage.get(REALTIME_PROJECT_KEY);
        if (project) this.bind(project);
      });
    }

    bind(project) {
      this.project = project;
      const env = this.baseEnv;
      const stub = storeStub(env, project);
      const bound = Object.create(env, {
        _APP_STORE_PUBLISHES: { value: "store" },
        PLATFORM: { value: new RemoteD1(stub, project, env) },
        EVENTS: { value: new RemoteQueue(stub, project) },
        REALTIME: { value: new RealtimeRoute(env.PROJECT_REALTIME) },
      });
      this.inner = new Realtime(this.ctx, bound);
    }

    async fetch(request) {
      if (!this.inner) {
        const project = request.headers.get("x-fullboard-store-project");
        if (!project) return new Response("Not found", { status: 404 });
        await this.ctx.storage.put(REALTIME_PROJECT_KEY, project);
        this.bind(project);
      }
      return this.inner.fetch(request);
    }

    async webSocketMessage(ws, message) {
      return this.inner?.webSocketMessage(ws, message);
    }

    async webSocketClose(ws, code, reason, clean) {
      return this.inner?.webSocketClose(ws, code, reason, clean);
    }

    async webSocketError(ws, error) {
      return this.inner?.webSocketError(ws, error);
    }

    async alarm(info) {
      return this.inner?.alarm?.(info);
    }
  };
}


// ---- Session bookmarks (docs/per-project-storage.md §7) ---------------------

const BOOKMARK_OBJECTS = 32;
// How long a session read waits for a replica to reach its bookmark before it pulls.
const SESSION_BEHIND_MS = 25;
// Under session consistency, a replica's shipments leave at most this often.
const SESSION_SHIP_MS = 50;
const BOOKMARK_KEYS_KEPT = 200_000;

/**
 * A project's session bookmarks: for each client key (its address, and its key,
 * session or JWT digest), the log position of its last write. Held in memory;
 * an object that restarted lately answers `unknown` for a key it does not
 * hold, and the Worker then reads at the primary's current position.
 */
export function storeBookmarksClass(Base = Object) {
  return class StoreBookmarks extends Base {
    constructor(ctx, env) {
      super(ctx, env);
      this.positions = new Map();
      this.bornAt = Date.now();
      const memory = Number(env._APP_STORE_BOOKMARK_MEMORY_MS ?? BOOKMARK_MEMORY_MS);
      this.memoryMs = Number.isFinite(memory) && memory >= 0 ? memory : BOOKMARK_MEMORY_MS;
    }

    /** The highest position among `keys`, or null when one may have been forgotten. */
    async position(keys) {
      let best = 0;
      let unknown = false;
      for (const key of keys) {
        const seq = this.positions.get(key);
        if (seq === undefined) unknown ||= Date.now() - this.bornAt < this.memoryMs;
        else best = Math.max(best, seq);
      }
      return unknown ? null : best;
    }

    async remember(keys, seq) {
      for (const key of keys) {
        const known = this.positions.get(key) ?? 0;
        this.positions.delete(key);
        this.positions.set(key, Math.max(seq, known));
      }
      // The oldest keys go first (insertion order); they only lose read-your-writes after
      // they have not written for a long while.
      while (this.positions.size > BOOKMARK_KEYS_KEPT) this.positions.delete(this.positions.keys().next().value);
    }
  };
}

// A bookmark forgotten by a restart can only belong to a write this recent
// (`_APP_STORE_BOOKMARK_MEMORY_MS`; the replica proof sets 0 to test bookmarks alone).
const BOOKMARK_MEMORY_MS = 15 * 60_000;

async function digest(text) {
  const bytes = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  return Array.from(bytes.slice(0, 12), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/**
 * A client's bookmark key: the digest of its credential (key, session or JWT),
 * or its address when it sends none. Clients behind one address (an office, a
 * load test) keep separate bookmarks once they hold credentials.
 */
async function clientKey(request, project) {
  const cookie = request.headers.get("cookie") ?? "";
  const session = /(?:^|;\s*)a_session_[^=]*=([^;]+)/.exec(cookie)?.[1];
  const credential =
    request.headers.get("x-appwrite-key") ?? request.headers.get("x-appwrite-session") ?? request.headers.get("x-appwrite-jwt") ?? session;
  return credential ? credentialKey(project, credential) : `ip:${request.headers.get("cf-connecting-ip") ?? "local"}`;
}

async function credentialKey(project, credential) {
  return `cred:${await digest(`${project}:${credential}`)}`;
}

/**
 * The keys a request's writes are remembered under: its own, its address
 * (an anonymous request's next one may come with the session it created), and
 * any credential it just issued (a session cookie or secret, a JWT), so a
 * client that signs in reads its own writes with its new credential.
 */
async function writeKeys(request, response, project, own) {
  const keys = new Set([own, `ip:${request.headers.get("cf-connecting-ip") ?? "local"}`]);
  for (const cookie of response.headers.getSetCookie?.() ?? []) {
    const issued = /^a_session_[^=]*=([^;]+)/.exec(cookie)?.[1];
    if (issued) keys.add(await credentialKey(project, issued));
  }
  if (request.method === "POST" && response.status === 201 && /\/(?:sessions|jwts?|tokens)(?:\/|$)/.test(new URL(request.url).pathname)) {
    try {
      const body = await response.clone().json();
      for (const issued of [body?.secret, body?.jwt]) if (typeof issued === "string" && issued) keys.add(await credentialKey(project, issued));
    } catch {}
  }
  return [...keys];
}

/** Each key's bookmark object; a client's keys may live in two of them. */
function bookmarkGroups(env, project, keys) {
  const groups = new Map();
  for (const key of keys) {
    let hash = 0;
    for (const char of key) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
    const name = `${project}#b${hash % BOOKMARK_OBJECTS}`;
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(key);
  }
  return [...groups].map(([name, group]) => ({ stub: env.STORE_BOOKMARKS.get(env.STORE_BOOKMARKS.idFromName(name)), keys: group }));
}

const touched = new Map();
const TOUCH_INTERVAL_MS = 600_000;

/**
 * Serve a store project's request in the Worker. Realtime upgrades and
 * internal calls still go to the object, which owns the sockets; a console
 * request first refreshes the object's console projection.
 */
export async function runInWorker(RustWorker, env, ctx, project, request) {
  const url = new URL(request.url);
  const upgrade = (request.headers.get("upgrade") ?? "").toLowerCase() === "websocket";
  if ((upgrade && !env.PROJECT_REALTIME) || String(env._APP_STORE_EXECUTION ?? "worker") === "object") return forwardToStore(env, project, request);
  const stub = storeStub(env, project);
  const consoleRequest =
    request.headers.get("x-appwrite-project") === "console" ||
    request.headers.get("x-appwrite-mode") === "admin" ||
    url.searchParams.get("mode") === "admin";
  if (consoleRequest) await stub.refreshConsoleFor(project);
  // Every read-only statement goes to a read replica when the project has some
  // (`_APP_STORE_READ_REPLICAS`), in any request; writes and mixed batches go to
  // the primary. Strict consistency: a replica answers only within its read
  // lease, which no write outlives (`ProjectStore.replicate`), so a read sees
  // every answered write. Session consistency: writes do not wait for
  // replicas, and a read names its client's bookmark (its last write, kept in
  // `StoreBookmarks`), so a client always sees its own writes.
  const database = new RemoteD1(stub, project, env);
  const session = sessionConsistency(env) && env.STORE_BOOKMARKS;
  const ownKey = session ? await clientKey(request, project) : null;
  if (session) database.bookmarks = bookmarkGroups(env, project, [ownKey]);
  const bound = Object.create(env, {
    // The store publishes its own outbox rows (`ProjectStore.publishOutbox`).
    _APP_STORE_PUBLISHES: { value: "store" },
    PLATFORM: { value: database },
    EVENTS: { value: new RemoteQueue(stub, project) },
    REALTIME: { value: realtimeBinding(env, stub) },
  });
  const started = Date.now();
  let response = await RustWorker.prototype.fetch.call({ env: bound, ctx }, request);
  // The client's next request, on any isolate, reads at least up to these writes.
  if (session && database.seq > 0) await database.rememberWrites(bookmarkGroups(env, project, await writeKeys(request, response, project, ownKey)));
  const last = touched.get(project) ?? 0;
  if (Date.now() - last > TOUCH_INTERVAL_MS) {
    touched.set(project, Date.now());
    ctx.waitUntil(stub.afterRequest(project).catch((error) => console.error(`Store follow-up failed: ${error}`)));
  }
  if (String(env._APP_STORE_TIMING ?? "") === "enabled") {
    // Statement calls the request made before answering (not its waitUntil work).
    const { primary, primaryMs, primaryRows, replicaWaitMs, replica, replicaMs, replicaRows } = database.calls;
    response = new Response(response.body, response);
    response.headers.set(
      "x-fullboard-store-timing",
      `primary=${primary};primary_ms=${primaryMs};primary_rows=${primaryRows};primary_replica_wait_ms=${replicaWaitMs};replica=${replica};replica_ms=${replicaMs};replica_rows=${replicaRows};total_ms=${Date.now() - started}`,
    );
  }
  return response;
}
