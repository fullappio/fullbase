#!/usr/bin/env node
// Partition the registered HTTP parity manifests into groups that can share one
// freshly seeded state.
//
// `run-ab-parity.sh` seeds the reference and the candidate from one plan. The
// manifests were written against that freshly seeded state, and many of them
// write shared fixtures (rows, relationship tables, project settings) without
// cleaning up. Running all of them against one state makes a later manifest
// observe an earlier manifest's writes on *both* sides, so the expectation
// fails for a reason that says nothing about the candidate.
//
// This tool derives, for every registered manifest, the set of resources it
// reads and writes from the scenario methods, paths, headers and bodies; two
// manifests conflict when one writes a resource the other reads or writes. It
// then colours the conflict graph (DSatur) and writes the groups to
// `ab-partitions.json`. Each group runs against its own freshly seeded state
// with `run-ab-parity.sh --partitions crates/fullboard/migration/ab-partitions.json`.
//
// Resource model (a resource is a path; two accesses overlap when one path is
// a prefix of the other, and they conflict when at least one is a write):
//
//   project P   x-appwrite-project header, else the `project` query parameter,
//               else the project in an OAuth2 callback path, else `console`.
//               A Host header naming a seeded or created proxy rule domain
//               selects that rule's project.
//   databases   /v1/{databases,tablesdb,documentsdb,vectorsdb}/... share one
//               namespace: [P, db, <database>, <table>]. A table is the
//               finest unit because sequences, offsets, unique indexes and bulk
//               filters make every row write observable table-wide. A database
//               that holds a relationship (in a manifest or in a
//               `*-collections.jsonl` fixture) collapses to [P, db, <database>]
//               because relationship writes cascade across its tables.
//               Transactions are [P, tx, <id>]; staged operations also write
//               the table named in their body.
//   auth        /v1/account, /v1/users, /v1/teams and any request carrying a
//               session, cookie or JWT touch [P, auth]. Writes there conflict
//               with every other auth access in the project.
//   project     /v1/projects/<id>/..., /v1/organization/projects/<id>/... and
//               /v1/project/... writes are writes of the whole project [P]
//               (keys, policies, services and platforms change every request)
//               and of its console catalog entry [console, projects, P]. Reads
//               are [P, #project]. Catalog listings read [console, projects].
//   other       Every other request in a project is a read or a write of the
//               whole project [P]. Usage, logs, executions and event side
//               effects are therefore never under-approximated.
//   hosts       A request outside /v1 whose Host is a proxy rule domain runs a
//               deployment or a redirect and writes the rule's whole project
//               (executions, logs). Any other host reaches the console router.
//   global      /v1/mock/... is [global, mock], /v1/health... [global, health],
//               console pages are [global, console-ui].
//
// Captured path values ({{name}}) are unique to the manifest that captured
// them and never overlap another manifest.
//
// Deployment artifacts (`ab-programs.json`): a manifest's `installs` and
// `overlays` are applied to its partition's fresh state before it runs, so
// they write the whole project [P] of every install and of every project an
// overlay fixture names. A manifest with `after: M` reads what M creates: the
// two form one unit, always share a partition (their mutual conflict is the
// point) and run in that order. A manifest's `environment` (the `_APP_DOMAIN`
// its partition boots with) is a run-wide setting: two manifests whose
// environments differ conflict on [global, environment].
//
// Usage, from the repository root:
//
//   node crates/fullboard/migration/ab-partitions.mjs            # write ab-partitions.json
//   node crates/fullboard/migration/ab-partitions.mjs --check    # exit 1 if the checked-in file is stale
//   node crates/fullboard/migration/ab-partitions.mjs --verify FILE
//       # exit 1 if any group of FILE puts two conflicting manifests together;
//       # prints `stale` on stderr when FILE was generated from other inputs.
//   node crates/fullboard/migration/ab-partitions.mjs --explain A B
//       # print the resources on which manifests A and B conflict

import { createHash } from "node:crypto";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const MIGRATION_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(MIGRATION_DIR, "../../..");
const SCENARIOS_DIR = join(MIGRATION_DIR, "scenarios");
const FIXTURES_DIR = join(MIGRATION_DIR, "fixtures");
const PARITY_HTTP = join(MIGRATION_DIR, "src/parity_http.rs");
const MAIN_RS = join(MIGRATION_DIR, "src/main.rs");
const OUTPUT = join(MIGRATION_DIR, "ab-partitions.json");
const PROGRAMS = join(MIGRATION_DIR, "ab-programs.json");
const SCHEMA = "fullboard.ab-partitions/1";

const READ_METHODS = new Set(["GET", "HEAD", "OPTIONS"]);
const DB_APIS = new Set(["databases", "tablesdb", "documentsdb", "vectorsdb"]);
const TABLE_WORDS = new Set(["tables", "collections"]);
const AUTH_FAMILIES = new Set(["account", "users", "teams"]);
const CREDENTIAL_HEADERS = new Set(["x-appwrite-session", "x-appwrite-jwt", "cookie", "x-fallback-cookies"]);

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

function registeredManifests() {
  const source = readFileSync(PARITY_HTTP, "utf8");
  const start = source.indexOf("pub fn append_scenario_ids(");
  if (start < 0) throw new Error(`cannot find append_scenario_ids in ${PARITY_HTTP}`);
  const end = source.indexOf("\n}", start);
  const body = source.slice(start, end);
  const names = new Set();
  for (const match of body.matchAll(/scenarios\/([a-z0-9-]+\.json)/g)) names.add(match[1]);
  return [...names].sort();
}

function referenceCommit() {
  const match = readFileSync(MAIN_RS, "utf8").match(/^const REFERENCE: &str = "([0-9a-f]+)";/m);
  return match ? match[1] : "";
}

function jsonl(file) {
  return readFileSync(file, "utf8")
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line));
}

// Domains served by a proxy rule, from the seed fixtures. Manifests that create
// a rule add to this map while they are analysed.
function fixtureRuleDomains(hashInputs) {
  const domains = new Map();
  for (const name of readdirSync(FIXTURES_DIR).filter((f) => f.endsWith("-rules.jsonl") || f === "proxy-rules.jsonl").sort()) {
    const file = join(FIXTURES_DIR, name);
    hashInputs.push([`fixtures/${name}`, readFileSync(file)]);
    for (const row of jsonl(file)) {
      const domain = row?.rule?.domain;
      if (typeof domain === "string" && typeof row.projectId === "string") domains.set(domain.toLowerCase(), row.projectId);
    }
  }
  return domains;
}

// Databases with a relationship column in a seed fixture.
function fixtureRelationalDatabases(hashInputs) {
  const relational = new Set();
  for (const name of readdirSync(FIXTURES_DIR).filter((f) => f.endsWith("-collections.jsonl")).sort()) {
    const file = join(FIXTURES_DIR, name);
    hashInputs.push([`fixtures/${name}`, readFileSync(file)]);
    for (const row of jsonl(file)) {
      const collection = row.collection ?? row;
      const database = collection?.databaseId ?? row.databaseId;
      const attributes = Array.isArray(collection?.attributes) ? collection.attributes : [];
      if (typeof database === "string" && typeof row.projectId === "string" && attributes.some((a) => a?.type === "relationship")) {
        relational.add(`${row.projectId}/${database}`);
      }
    }
  }
  return relational;
}

// ---------------------------------------------------------------------------
// Request → accesses
// ---------------------------------------------------------------------------

// Per-manifest installs, overlays and `after` links from ab-programs.json.
function programs(hashInputs, names) {
  const raw = readFileSync(PROGRAMS);
  hashInputs.push(["ab-programs.json", raw]);
  const document = JSON.parse(raw);
  const writes = new Map();
  const after = new Map();
  const environment = new Map();
  for (const [manifest, entry] of Object.entries(document.manifests ?? {})) {
    if (!names.includes(manifest)) throw new Error(`ab-programs.json names ${manifest}, which is not a registered HTTP manifest`);
    const projects = new Set();
    for (const install of entry.installs ?? []) projects.add(install.project);
    for (const line of entry.overlays ?? []) {
      const fixture = line.slice(line.indexOf(":") + 1);
      const file = join(FIXTURES_DIR, fixture);
      hashInputs.push([`fixtures/${fixture}`, readFileSync(file)]);
      for (const row of jsonl(file)) if (typeof row?.projectId === "string") projects.add(row.projectId);
    }
    if (projects.size) writes.set(manifest, projects);
    if (entry.environment !== undefined) environment.set(manifest, JSON.stringify(Object.entries(entry.environment).sort()));
    if (entry.after !== undefined) {
      if (!names.includes(entry.after) || entry.after === manifest) throw new Error(`${manifest}: after names an unknown manifest ${entry.after}`);
      after.set(manifest, entry.after);
    }
  }
  return { writes, after, environment };
}

// The run-wide environment a manifest needs, as a comparable key ("" = default).
function environmentOf(installed, name) {
  return installed.environment.get(name) ?? "";
}

// Manifests joined by `after` links, each listed prerequisite first.
function units(names, after) {
  const root = (n) => {
    const seen = new Set();
    while (after.has(n)) {
      if (seen.has(n)) throw new Error(`ab-programs.json: after links form a cycle through ${n}`);
      seen.add(n);
      n = after.get(n);
    }
    return n;
  };
  const depth = (n) => (after.has(n) ? 1 + depth(after.get(n)) : 0);
  const members = new Map();
  for (const n of names) {
    const r = root(n);
    (members.get(r) ?? members.set(r, []).get(r)).push(n);
  }
  for (const list of members.values()) list.sort((a, b) => depth(a) - depth(b) || (a < b ? -1 : 1));
  return { root, members };
}

function lowerHeaders(headers) {
  const out = {};
  for (const [key, value] of Object.entries(headers ?? {})) out[key.toLowerCase()] = value;
  return out;
}

function splitPath(raw) {
  const [path, query = ""] = raw.split("?", 2);
  const params = new URLSearchParams(query);
  const segments = path.split("/").filter((s) => s !== "");
  return { segments, params };
}

function scenarioProject(scenario, headers, params, segments, domains) {
  if (typeof headers["x-appwrite-project"] === "string") return headers["x-appwrite-project"];
  if ((scenario.headers_from_capture ?? {})["x-appwrite-project"]) return null;
  if (params.get("project")) return params.get("project");
  // /v1/account/{sessions,tokens}/oauth2/callback/<provider>/<project>
  const callback = segments.indexOf("callback");
  if (segments[0] === "v1" && segments[1] === "account" && callback > 0 && segments.length > callback + 2) {
    return segments[callback + 2];
  }
  const host = typeof headers.host === "string" ? headers.host.toLowerCase().split(":")[0] : "";
  if (host && domains.has(host)) return domains.get(host);
  return "console";
}

function unique(value, manifest) {
  return typeof value === "string" && value.includes("{{") ? `${value}@${manifest}` : value;
}

class Accesses {
  constructor() {
    this.reads = new Set();
    this.writes = new Set();
  }
  add(write, ...path) {
    (write ? this.writes : this.reads).add(path.join("\u0000"));
  }
}

function analyse(manifestName, manifest, ctx) {
  const acc = new Accesses();
  const notes = new Set();
  for (const scenario of manifest.scenarios) {
    const method = String(scenario.method).toUpperCase();
    const write = !READ_METHODS.has(method);
    const headers = lowerHeaders(scenario.headers);
    const captured = lowerHeaders(scenario.headers_from_capture);
    const { segments, params } = splitPath(scenario.path);
    const body = scenario.json_body && typeof scenario.json_body === "object" ? scenario.json_body : {};
    const project = scenarioProject(scenario, headers, params, segments, ctx.domains);
    if (project === null) {
      // The project is only known at run time: treat as a write to everything.
      acc.add(true, "*");
      notes.add("captured project header: conflicts with every manifest");
      continue;
    }
    const P = unique(project, manifestName);

    // Any credential bound to a user reads that project's auth domain.
    if ([...CREDENTIAL_HEADERS].some((h) => h in headers || h in captured)) acc.add(false, P, "auth");

    if (segments[0] !== "v1") {
      const host = typeof headers.host === "string" ? headers.host.toLowerCase().split(":")[0] : "";
      if (host && ctx.domains.has(host)) {
        // A request served by a deployment or a redirect rule. Executing a
        // deployment writes executions and logs in that project.
        acc.add(true, P);
      } else {
        // No seeded or manifest-created rule serves this host, so the API's
        // own console router answers it.
        acc.add(write, "global", "console-ui");
      }
      continue;
    }

    const [, family, ...rest] = segments;
    const seg = rest.map((s) => unique(s, manifestName));

    if (family === "mock") {
      acc.add(write, "global", "mock");
      continue;
    }
    if (family === "health") {
      acc.add(write, "global", "health");
      continue;
    }
    if (family === "console") {
      acc.add(write, "console", "console", ...seg.slice(0, 1));
      continue;
    }

    // Console catalog and project settings.
    const projectRoute = (target, sub) => {
      const T = unique(target, manifestName);
      if (write) {
        acc.add(true, T);
        acc.add(true, "console", "projects", T);
      } else {
        acc.add(false, T, "#project", ...sub.slice(0, 1));
        acc.add(false, "console", "projects", T);
      }
    };
    if (family === "projects" || (family === "organization" && rest[0] === "projects")) {
      const tail = family === "projects" ? seg : seg.slice(1);
      if (tail.length === 0) {
        if (write) {
          const created = body.projectId;
          if (typeof created === "string") projectRoute(created, []);
          else acc.add(true, "console", "projects", `+new@${manifestName}`);
        } else {
          acc.add(false, "console", "projects");
        }
      } else {
        projectRoute(tail[0], tail.slice(1));
      }
      continue;
    }
    if (family === "organization") {
      acc.add(write, "console", "organization", ...seg.slice(0, 2));
      if (write && typeof body.projectId === "string") projectRoute(body.projectId, []);
      continue;
    }
    if (family === "project") {
      if (write) {
        acc.add(true, P);
        acc.add(true, "console", "projects", P);
      } else {
        acc.add(false, P);
      }
      continue;
    }

    if (AUTH_FAMILIES.has(family)) {
      acc.add(write, P, "auth");
      continue;
    }

    if (DB_APIS.has(family)) {
      analyseDatabase(acc, notes, { P, project, write, method, seg, rest, body, manifestName, ctx });
      continue;
    }

    // Everything else in the project.
    acc.add(write, P);
  }
  return { acc, notes };
}

function tableKey(ctx, project, P, database, table) {
  if (ctx.relational.has(`${project}/${database}`)) return [P, "db", database];
  return table === undefined ? [P, "db", database] : [P, "db", database, table];
}

function analyseDatabase(acc, notes, { P, project, write, method, seg, rest, body, manifestName, ctx }) {
  if (seg.length === 0) {
    // List or create databases.
    if (write && typeof body.databaseId === "string") acc.add(true, P, "db", unique(body.databaseId, manifestName));
    else acc.add(write, P, "db");
    return;
  }
  if (seg[0] === "usage") {
    acc.add(write, P);
    return;
  }
  if (rest[0] === "transactions") {
    if (seg.length === 1) {
      // Creating a transaction mints a fresh id; listing reads them all.
      if (write) acc.add(true, P, "tx", `+new@${manifestName}`);
      else acc.add(false, P, "tx");
    } else {
      acc.add(write, P, "tx", seg[1]);
    }
    for (const op of Array.isArray(body.operations) ? body.operations : []) {
      const database = op?.databaseId;
      const table = op?.tableId ?? op?.collectionId;
      if (typeof database === "string") acc.add(true, ...tableKey(ctx, project, P, database, typeof table === "string" ? table : undefined));
      else acc.add(true, P, "db");
    }
    return;
  }
  const database = seg[0];
  if (seg.length === 1 || !TABLE_WORDS.has(rest[1])) {
    // The database itself, its usage, or a route we do not model below it.
    if (seg[1] === "usage") acc.add(false, P);
    else acc.add(write, P, "db", database);
    return;
  }
  if (seg.length === 2) {
    // List or create tables.
    const created = body.tableId ?? body.collectionId;
    if (write && typeof created === "string") acc.add(true, ...tableKey(ctx, project, P, database, unique(created, manifestName)));
    else acc.add(write, P, "db", database);
    return;
  }
  const table = seg[2];
  if (seg[3] === "usage") {
    acc.add(false, P);
    return;
  }
  // A relationship column joins its tables; the related database is the same.
  if (write && (rest[3] === "columns" || rest[3] === "attributes") && rest[4] === "relationship") {
    ctx.relational.add(`${project}/${database}`);
    notes.add(`relationship created in ${project}/${database}`);
  }
  acc.add(write, ...tableKey(ctx, project, P, database, table));
}

// ---------------------------------------------------------------------------
// Conflicts and colouring
// ---------------------------------------------------------------------------

function overlaps(a, b) {
  if (a === "*" || b === "*") return true;
  const x = a.split("\u0000");
  const y = b.split("\u0000");
  const n = Math.min(x.length, y.length);
  for (let i = 0; i < n; i++) if (x[i] !== y[i]) return false;
  return true;
}

function conflictResources(a, b) {
  const found = new Set();
  for (const w of a.acc.writes) {
    for (const r of [...b.acc.writes, ...b.acc.reads]) if (overlaps(w, r)) found.add(`${display(w)} <-> ${display(r)}`);
  }
  for (const w of b.acc.writes) {
    for (const r of a.acc.reads) if (overlaps(w, r)) found.add(`${display(r)} <-> ${display(w)}`);
  }
  return [...found].sort();
}

function display(key) {
  return key.split("\u0000").join("/");
}

function dsatur(names, edges) {
  const colour = new Map();
  const degree = (n) => edges.get(n).size;
  while (colour.size < names.length) {
    let best = null;
    let bestSat = -1;
    for (const n of names) {
      if (colour.has(n)) continue;
      const sat = new Set([...edges.get(n)].filter((m) => colour.has(m)).map((m) => colour.get(m))).size;
      if (sat > bestSat || (sat === bestSat && (degree(n) > degree(best) || (degree(n) === degree(best) && n < best)))) {
        best = n;
        bestSat = sat;
      }
    }
    const used = new Set([...edges.get(best)].filter((m) => colour.has(m)).map((m) => colour.get(m)));
    let c = 0;
    while (used.has(c)) c++;
    colour.set(best, c);
  }
  return colour;
}

// A greedy clique: a lower bound on the number of partitions.
function greedyClique(names, edges) {
  let best = [];
  for (const start of names) {
    const clique = [start];
    const candidates = [...edges.get(start)].sort((a, b) => edges.get(b).size - edges.get(a).size || (a < b ? -1 : 1));
    for (const c of candidates) if (clique.every((m) => edges.get(c).has(m))) clique.push(c);
    if (clique.length > best.length) best = clique;
  }
  return best.sort();
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function build() {
  const hashInputs = [];
  const names = registeredManifests();
  hashInputs.push(["src/parity_http.rs#registry", Buffer.from(names.join("\n"))]);
  const ctx = {
    domains: fixtureRuleDomains(hashInputs),
    relational: fixtureRelationalDatabases(hashInputs),
  };
  const manifests = new Map();
  for (const name of names) {
    const raw = readFileSync(join(SCENARIOS_DIR, name));
    hashInputs.push([`scenarios/${name}`, raw]);
    manifests.set(name, JSON.parse(raw));
  }
  // Proxy rules created by manifests route their domain to the creating project.
  for (const [name, manifest] of manifests) {
    for (const s of manifest.scenarios) {
      const h = lowerHeaders(s.headers);
      if (String(s.method).toUpperCase() === "POST" && s.path.startsWith("/v1/proxy/rules") && typeof s.json_body?.domain === "string" && typeof h["x-appwrite-project"] === "string") {
        ctx.domains.set(s.json_body.domain.toLowerCase(), h["x-appwrite-project"]);
      }
    }
  }
  // Two passes: the first discovers databases that gain a relationship in any
  // manifest, the second keys every table of those databases at database level.
  for (const [name, manifest] of manifests) analyse(name, manifest, ctx);
  const analysed = new Map();
  for (const [name, manifest] of manifests) analysed.set(name, analyse(name, manifest, ctx));
  const installed = programs(hashInputs, names);
  for (const [name, projects] of installed.writes) {
    for (const project of projects) analysed.get(name).acc.add(true, project);
  }
  const { root, members } = units(names, installed.after);

  const edges = new Map(names.map((n) => [n, new Set()]));
  const pairs = [];
  for (let i = 0; i < names.length; i++) {
    for (let j = i + 1; j < names.length; j++) {
      const resources = conflictResources(analysed.get(names[i]), analysed.get(names[j]));
      if (environmentOf(installed, names[i]) !== environmentOf(installed, names[j])) resources.push("global/environment");
      if (resources.length) {
        edges.get(names[i]).add(names[j]);
        edges.get(names[j]).add(names[i]);
        pairs.push([names[i], names[j]]);
      }
    }
  }
  // Colour units, not manifests: a unit conflicts with another when any of
  // their members do; the conflicts inside a unit are its `after` order.
  const roots = [...members.keys()].sort();
  const unitEdges = new Map(roots.map((r) => [r, new Set()]));
  for (const [a, b] of pairs) {
    const [x, y] = [root(a), root(b)];
    if (x === y) continue;
    unitEdges.get(x).add(y);
    unitEdges.get(y).add(x);
  }
  const colour = dsatur(roots, unitEdges);
  const groups = [];
  for (const r of roots) {
    const c = colour.get(r);
    (groups[c] ??= []).push(r);
  }
  for (let i = 0; i < groups.length; i++) groups[i] = groups[i].flatMap((r) => members.get(r));
  // Largest group first so the shared seed is amortised early; ties by name.
  groups.sort((a, b) => b.length - a.length || (a[0] < b[0] ? -1 : 1));
  const clique = greedyClique(names, edges);

  const hash = createHash("sha256");
  for (const [label, bytes] of hashInputs.sort((a, b) => (a[0] < b[0] ? -1 : 1))) {
    hash.update(label);
    hash.update("\0");
    hash.update(bytes);
    hash.update("\0");
  }

  const perManifest = {};
  for (const n of names) {
    const { acc, notes } = analysed.get(n);
    perManifest[n] = {
      writes: [...acc.writes].map(display).sort(),
      reads: [...acc.reads].filter((r) => !acc.writes.has(r)).map(display).sort(),
      conflicts: [...edges.get(n)].sort(),
      ...(installed.after.has(n) ? { after: installed.after.get(n) } : {}),
      ...(notes.size ? { notes: [...notes].sort() } : {}),
    };
  }
  return {
    document: {
      schema: SCHEMA,
      generated_by: "node crates/fullboard/migration/ab-partitions.mjs",
      reference: referenceCommit(),
      inputs_sha256: hash.digest("hex"),
      summary: {
        manifests: names.length,
        partitions: groups.length,
        conflict_pairs: pairs.length,
        largest_conflict_clique: clique.length,
      },
      largest_conflict_clique: clique,
      partitions: groups.map((members, index) => ({ id: `p${String(index + 1).padStart(2, "0")}`, manifests: members })),
      manifests: perManifest,
    },
    analysed,
    edges,
    after: installed.after,
    installed,
  };
}

function serialise(document) {
  return `${JSON.stringify(document, null, 2)}\n`;
}

function verify(file) {
  const { document: current, edges, after } = build();
  const given = JSON.parse(readFileSync(file, "utf8"));
  const errors = [];
  if (given.schema !== SCHEMA) errors.push(`schema is ${given.schema}, expected ${SCHEMA}`);
  const seen = new Map();
  // Whether `first` is a prerequisite of `second`, directly or through a chain
  // of `after` links (a unit runs its whole chain in order).
  const precedes = (first, second) => {
    for (let n = after.get(second); n !== undefined; n = after.get(n)) if (n === first) return true;
    return false;
  };
  for (const group of given.partitions ?? []) {
    if (typeof group.id !== "string" || !Array.isArray(group.manifests)) {
      errors.push("every partition needs an id and a manifests array");
      continue;
    }
    for (const m of group.manifests) {
      if (!edges.has(m)) errors.push(`${group.id}: ${m} is not a registered HTTP manifest`);
      else if (seen.has(m)) errors.push(`${m} appears in ${seen.get(m)} and ${group.id}`);
      seen.set(m, group.id);
    }
    for (let i = 0; i < group.manifests.length; i++) {
      for (let j = i + 1; j < group.manifests.length; j++) {
        const [a, b] = [group.manifests[i], group.manifests[j]];
        if (precedes(a, b)) continue;
        if (precedes(b, a)) {
          errors.push(`${group.id}: ${a} must run after ${b}`);
          continue;
        }
        if (edges.get(a)?.has(b)) errors.push(`${group.id}: ${a} and ${b} conflict`);
      }
    }
  }
  for (const [dependent, prerequisite] of after) {
    if (seen.has(dependent) && seen.get(dependent) !== seen.get(prerequisite)) {
      errors.push(`${dependent} must share a partition with ${prerequisite}`);
    }
  }
  if (given.inputs_sha256 !== current.inputs_sha256) {
    process.stderr.write(`stale: ${relative(process.cwd(), file)} was generated from other inputs; regenerate with node crates/fullboard/migration/ab-partitions.mjs\n`);
  }
  for (const e of errors) process.stderr.write(`error: ${e}\n`);
  if (errors.length === 0) process.stdout.write(`ok: ${(given.partitions ?? []).length} partition(s), no conflicting pair shares a partition\n`);
  return errors.length === 0 ? 0 : 1;
}

function main(argv) {
  if (argv[0] === "--verify") {
    if (!argv[1]) throw new Error("--verify needs a file");
    return verify(argv[1]);
  }
  if (argv[0] === "--explain") {
    const { analysed, installed } = build();
    const [a, b] = [argv[1], argv[2]];
    if (!analysed.has(a) || !analysed.has(b)) throw new Error("--explain needs two registered manifest names");
    const resources = conflictResources(analysed.get(a), analysed.get(b));
    if (environmentOf(installed, a) !== environmentOf(installed, b)) resources.push("global/environment");
    process.stdout.write(resources.length ? `${resources.join("\n")}\n` : "no conflict\n");
    return 0;
  }
  const { document } = build();
  const text = serialise(document);
  if (argv[0] === "--check") {
    let existing = "";
    try {
      existing = readFileSync(OUTPUT, "utf8");
    } catch {}
    if (existing !== text) {
      process.stderr.write(`stale: ${relative(REPO_ROOT, OUTPUT)} differs from the current analysis; regenerate it\n`);
      return 1;
    }
    process.stdout.write(`ok: ${document.summary.partitions} partition(s) for ${document.summary.manifests} manifest(s)\n`);
    return 0;
  }
  if (argv.length) throw new Error(`unknown argument: ${argv[0]}`);
  writeFileSync(OUTPUT, text);
  process.stdout.write(
    `wrote ${relative(REPO_ROOT, OUTPUT)}: ${document.summary.partitions} partition(s), ${document.summary.manifests} manifest(s), ` +
      `${document.summary.conflict_pairs} conflicting pair(s), largest clique ${document.summary.largest_conflict_clique}\n`,
  );
  return 0;
}

try {
  process.exitCode = main(process.argv.slice(2));
} catch (error) {
  process.stderr.write(`error: ${error.message}\n`);
  process.exitCode = 2;
}
