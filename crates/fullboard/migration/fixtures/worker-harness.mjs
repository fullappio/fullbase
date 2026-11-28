// Shared helpers for the Miniflare proofs that boot a freshly migrated D1.
//
// Miniflare's D1 `exec()` accepts a single statement, so migrations are split
// into complete statements while keeping trigger bodies and quoted text intact.

import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createHash, createHmac } from "node:crypto";

const JWT_HEADER = { typ: "JWT", alg: "HS256" };

function clean(sql) {
  let output = "";
  let quote = null;
  let lineComment = false;
  let blockComment = false;
  for (let i = 0; i < sql.length; i += 1) {
    const character = sql[i];
    if (lineComment) {
      if (character === "\n") {
        lineComment = false;
        output += character;
      } else output += " ";
      continue;
    }
    if (blockComment) {
      if (character === "*" && sql[i + 1] === "/") {
        blockComment = false;
        output += "  ";
        i += 1;
      } else output += character === "\n" ? character : " ";
      continue;
    }
    if (quote) {
      output += character;
      if (character === quote) {
        if (sql[i + 1] === quote) {
          output += sql[i + 1];
          i += 1;
        } else quote = null;
      }
      continue;
    }
    if (character === "-" && sql[i + 1] === "-") {
      lineComment = true;
      output += "  ";
      i += 1;
      continue;
    }
    if (character === "/" && sql[i + 1] === "*") {
      blockComment = true;
      output += "  ";
      i += 1;
      continue;
    }
    if (character === "'" || character === '"' || character === "`") quote = character;
    output += character;
  }
  return output;
}

export function splitStatements(raw) {
  const sql = clean(raw);
  const statements = [];
  let start = 0;
  let quote = null;
  let word = "";
  let trigger = false;
  let depth = 0;
  const flushWord = () => {
    if (!word) return;
    const upper = word.toUpperCase();
    if (!trigger && upper === "TRIGGER") trigger = true;
    if (trigger) {
      if (upper === "BEGIN" || upper === "CASE") depth += 1;
      else if (upper === "END") depth -= 1;
    }
    word = "";
  };
  for (let i = 0; i < sql.length; i += 1) {
    const character = sql[i];
    if (quote) {
      if (character === quote) {
        if (sql[i + 1] === quote) i += 1;
        else quote = null;
      }
      continue;
    }
    if (character === "'" || character === '"' || character === "`") {
      flushWord();
      quote = character;
      continue;
    }
    if (/[A-Za-z_]/.test(character)) {
      word += character;
      continue;
    }
    flushWord();
    if (character === ";") {
      if (trigger && depth > 0) continue;
      const statement = sql.slice(start, i + 1).trim();
      if (statement) statements.push(statement);
      start = i + 1;
      trigger = false;
      depth = 0;
    }
  }
  const tail = sql.slice(start).trim();
  if (tail) statements.push(tail);
  return statements;
}

export async function migrate(db, migrationsDirectory) {
  for (const file of readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort()) {
    for (const statement of splitStatements(readFileSync(resolve(migrationsDirectory, file), "utf8"))) {
      await db.prepare(statement).run();
    }
  }
}

export const sha256 = (value) => createHash("sha256").update(value).digest("hex");

export const b64url = (value) =>
  Buffer.from(typeof value === "string" ? value : JSON.stringify(value)).toString("base64url");

/** A token in the shape the reference and the Worker issuer both mint. */
export function signJwt(claims, key, header = JWT_HEADER) {
  const message = b64url(header) + "." + b64url(claims);
  return message + "." + createHmac("sha256", key).update(message).digest("base64url");
}

/** The base64 `{id, secret}` credential a session cookie or header carries. */
export const sessionCredential = (userId, secret) =>
  Buffer.from(JSON.stringify({ id: userId, secret })).toString("base64");

/**
 * The modules `entry.mjs` imports besides the bundle: the per-project store
 * (`project_store.mjs`), its migration list and the migrations as text, all
 * under the Worker source directory `root` (docs/per-project-storage.md).
 */
export function storeModules(root) {
  return [
    { type: "ESModule", path: resolve(root, "project_store.mjs") },
    { type: "ESModule", path: resolve(root, "store_migrations.mjs") },
    ...readdirSync(resolve(root, "migrations"))
      .filter((name) => name.endsWith(".sql"))
      .sort()
      .map((name) => ({ type: "Text", path: resolve(root, "migrations", name) })),
  ];
}
