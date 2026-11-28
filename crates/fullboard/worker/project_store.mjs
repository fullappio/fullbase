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

function d1Row(row) {
  for (const key of Object.keys(row)) {
    const value = row[key];
    if (value instanceof ArrayBuffer) row[key] = Array.from(new Uint8Array(value));
  }
  return row;
}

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
    const cursor = sql.exec(this.query, ...this.params);
    const results = cursor.toArray().map(d1Row);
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
    const cursor = sql.exec(this.query, ...this.params);
    const rows = cursor.raw().toArray().map((row) => row.map((value) => (value instanceof ArrayBuffer ? Array.from(new Uint8Array(value)) : value)));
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

/**
 * The project's store. `RustWorker` is the wasm `fetch` entrypoint class and
 * `migrations` the schema (a list, or a function of `env` returning it); the
 * Worker forwards a project's requests here.
 */
export function projectStoreClass(RustWorker, migrations) {
  return class ProjectStore {
    constructor(ctx, env) {
      this.ctx = ctx;
      this.storage = ctx.storage;
      const schema = typeof migrations === "function" ? migrations(env) : migrations;
      ctx.blockConcurrencyWhile(async () => applyMigrations(this.storage, schema));
      this.env = Object.create(env, { PLATFORM: { value: new D1Database(this.storage) } });
    }

    async fetch(request) {
      return RustWorker.prototype.fetch.call({ env: this.env, ctx: this.ctx }, request);
    }
  };
}
