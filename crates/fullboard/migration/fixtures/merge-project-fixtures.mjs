// Builds `campaign-projects.json`, the merged project fixture used by the
// multi-suite A/B seed plan.
//
// Several `*-projects.jsonl` files define the same project ID with different
// keys or platforms. Applying them in sequence leaves only the last file's
// children, because both the D1 importer and the reference adapter reconcile a
// project to the fixture being applied. This tool unions the children and
// merges the project settings once, so one project record carries every key
// and platform a suite may need.
//
// Usage, from the repository root:
//
//   node crates/fullboard/migration/fixtures/merge-project-fixtures.mjs
//
// It reads the fixture directory it lives in and writes
// `campaign-projects.json` next to itself. `project-oauth2-projects.jsonl` is
// excluded because its second project carries an envelope sealed with a
// synthetic historical key that the campaign does not configure;
// `project-oauth2-campaign-projects.jsonl` carries the same settings in clear
// and is merged instead. The OAuth2 start fixtures use a singular file name
// (`oauth2-*-project.jsonl`) and are merged explicitly.
//
// The owning team (`teamId`, `teamInternalId`) comes from whichever fixture
// names it; two fixtures naming different teams for one project are refused.
//
// Project variables (`variables`, or the historical `varsProject`) are unioned
// by `$id` like keys. `runtime-metadata-projects.jsonl` is the one fixture whose
// variables are left out: its `APPWRITE_FUNCTION_PROJECT_ID` shadow variable on
// `parity-proxy-a` changes the project variable list that
// `scenarios/project-variables.json` asserts, so the runtime-metadata suite
// keeps its own per-suite plan.

import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const directory = dirname(fileURLToPath(import.meta.url));
const excluded = new Set(["project-oauth2-projects.jsonl", "campaign-projects.json"]);
const included = new Set(["oauth2-fixed-project.jsonl", "oauth2-provider-project.jsonl"]);
const variablesExcluded = new Set(["runtime-metadata-projects.jsonl"]);

const files = readdirSync(directory)
  .filter((name) => (name.endsWith("-projects.jsonl") || included.has(name)) && !excluded.has(name))
  .sort();

const projects = new Map();
const children = new Map();

for (const file of files) {
  for (const raw of readFileSync(join(directory, file), "utf8").split("\n")) {
    if (!raw.trim()) {
      continue;
    }
    const record = JSON.parse(raw);
    const id = record.$id;
    if (!projects.has(id)) {
      const base = structuredClone(record);
      base.keys = [];
      base.platforms = [];
      delete base.variables;
      delete base.varsProject;
      projects.set(id, base);
      children.set(id, { keys: new Map(), platforms: new Map(), variables: new Map() });
    }
    const base = projects.get(id);
    for (const field of ["apis", "services", "auths", "prefs", "oAuthProviders"]) {
      if (record[field] === null || typeof record[field] !== "object") {
        continue;
      }
      base[field] ??= {};
      if (base[field] === null || typeof base[field] !== "object") {
        continue;
      }
      for (const [key, value] of Object.entries(record[field])) {
        if (value !== null && typeof value === "object" && !Array.isArray(value) && base[field][key] && typeof base[field][key] === "object") {
          base[field][key] = { ...base[field][key], ...value };
        } else if (!(key in base[field])) {
          base[field][key] = value;
        }
      }
    }
    if (Array.isArray(record.labels)) {
      base.labels = [...new Set([...(base.labels ?? []), ...record.labels])];
    }
    if (record.$permissions && !base.$permissions) {
      base.$permissions = record.$permissions;
    }
    for (const field of ["$createdAt", "$updatedAt", "$sequence"]) {
      base[field] ??= record[field];
    }
    // A project belongs to one organization. The first fixture may omit it
    // (most suites never read it), so take the owning team from whichever
    // fixture names it, and refuse two fixtures that name different teams.
    for (const field of ["teamId", "teamInternalId"]) {
      if (record[field] === null || record[field] === undefined) {
        continue;
      }
      if (base[field] !== null && base[field] !== undefined && base[field] !== record[field]) {
        throw new Error(`${file}: project ${id} ${field} ${record[field]} differs from an earlier fixture (${base[field]})`);
      }
      base[field] = record[field];
    }

    const merged = children.get(id);
    for (const key of record.keys ?? []) {
      if (typeof key.secret !== "string") {
        continue;
      }
      const existing = merged.keys.get(key.secret);
      if (existing) {
        existing.scopes = [...new Set([...(existing.scopes ?? []), ...(key.scopes ?? [])])];
        for (const field of ["$id", "name", "expire", "description", "accessedAt", "sdks", "$createdAt", "$updatedAt"]) {
          existing[field] ??= key[field];
        }
      } else {
        merged.keys.set(key.secret, structuredClone(key));
      }
    }
    if (!variablesExcluded.has(file)) {
      for (const variable of record.variables ?? record.varsProject ?? []) {
        const existing = merged.variables.get(variable.$id);
        if (existing && JSON.stringify(existing) !== JSON.stringify(variable)) {
          throw new Error(`${file}: project ${id} variable ${variable.$id} differs from an earlier fixture`);
        }
        merged.variables.set(variable.$id, structuredClone(variable));
      }
    }
    for (const source of record.platforms ?? []) {
      // A platform without a type is a web hostname: seed-reference.php
      // defaults it to `web`, while the D1 importer would store an empty type
      // that the candidate's registered-hosts view ignores. Make the default
      // explicit so both sides accept the same redirect hosts.
      const platform = { type: "web", ...source };
      const identity = [platform.$id, platform.type, platform.hostname, platform.key].join("\u0000");
      if (!merged.platforms.has(identity)) {
        merged.platforms.set(identity, structuredClone(platform));
      }
    }
  }
}

const output = [...projects.keys()].sort().map((id) => {
  const record = projects.get(id);
  const merged = children.get(id);
  record.keys = [...merged.keys.values()];
  record.platforms = [...merged.platforms.values()];
  if (merged.variables.size > 0) {
    record.variables = [...merged.variables.values()];
  }
  return JSON.stringify(record);
});

writeFileSync(join(directory, "campaign-projects.json"), `${output.join("\n")}\n`);
console.log(`wrote ${output.length} project(s) to campaign-projects.json`);