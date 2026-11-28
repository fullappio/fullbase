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

const RETRY_DELAY_MS = 30_000;
const MAX_ATTEMPTS = 5;
const QUEUE_NAME = "fullboard-events-store";

/**
 * The project's store. `RustWorker` is the wasm entrypoint class, `Realtime`
 * the Rust realtime object class, and `migrations` the schema (a list, or a
 * function of `env` returning it); the Worker forwards a project's requests
 * and realtime upgrades here.
 */
export function projectStoreClass(RustWorker, migrations, Realtime = null) {
  return class ProjectStore {
    constructor(ctx, env) {
      this.ctx = ctx;
      this.storage = ctx.storage;
      this.sql = ctx.storage.sql;
      const schema = typeof migrations === "function" ? migrations(env) : migrations;
      ctx.blockConcurrencyWhile(async () => {
        applyMigrations(this.storage, schema);
        this.sql.exec(
          "CREATE TABLE IF NOT EXISTS _store_queue (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, due_at_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0)",
        );
      });
      this.env = Object.create(env, {
        PLATFORM: { value: new D1Database(this.storage) },
        EVENTS: { value: new WorkerQueue(this) },
        REALTIME: { value: new DurableObjectNamespace(this) },
      });
      this.realtime = Realtime ? new Realtime(ctx, this.env) : null;
      this.draining = null;
    }

    async fetch(request) {
      const upgrade = (request.headers.get("upgrade") ?? "").toLowerCase() === "websocket";
      if (upgrade || new URL(request.url).hostname === "realtime.internal") return this.realtimeFetch(request);
      return RustWorker.prototype.fetch.call({ env: this.env, ctx: this.ctx }, request);
    }

    realtimeFetch(request) {
      if (!this.realtime) return new Response("Realtime is not served by this store", { status: 501 });
      return this.realtime.fetch(request);
    }

    webSocketMessage(ws, message) {
      return this.realtime?.webSocketMessage(ws, message);
    }

    webSocketClose(ws, code, reason, clean) {
      return this.realtime?.webSocketClose(ws, code, reason, clean);
    }

    webSocketError(ws, error) {
      return this.realtime?.webSocketError(ws, error);
    }

    async alarm(info) {
      if (this.realtime?.alarm) await this.realtime.alarm(info);
      await this.drain();
    }

    /** Run due messages now and keep an alarm for the next one. */
    wake() {
      this.ctx.waitUntil(this.drain());
    }

    async drain() {
      if (this.draining) return this.draining;
      this.draining = (async () => {
        try {
          for (;;) {
            const due = this.sql.exec("SELECT id, body, attempts FROM _store_queue WHERE due_at_ms <= ? ORDER BY id LIMIT 20", Date.now()).toArray();
            if (due.length === 0) break;
            await this.runBatch(due);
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
