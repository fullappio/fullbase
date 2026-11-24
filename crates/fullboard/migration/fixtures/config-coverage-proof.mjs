// Config catalogue coverage proof.
//
// The Worker embeds or generates several reference catalogues from `app/config`
// and from PHP classes. Some are read at build time (`build.rs`,
// `build/*.rs`), some are copied into `worker/data`, and some are hand-written
// mirrors in `src` that no generator checks. This proof reads the reference
// PHP files and the Worker artefacts (generated build outputs and the mirror
// tables in `src`) and fails when an entry is missing or differs.
//
// Usage, after a Worker build:
//
//   cargo +1.99.1 check -p fullboard-worker --offline
//   node crates/fullboard/migration/fixtures/config-coverage-proof.mjs
//
// The build output directory may be passed explicitly:
//
//   node crates/fullboard/migration/fixtures/config-coverage-proof.mjs \
//     target/debug/build/fullboard-worker-<hash>/out
//
// Exit status is 1 when a catalogue differs. Each line names the reference
// entry, the Worker consumer and the expected/actual values. `info` lines
// record a catalogue that has no Worker consumer yet; they never fail.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const out = (() => {
  try {
    return resolveBuildOutput(process.argv[2]);
  } catch (error) {
    console.error(`config coverage: ${error.message}`);
    process.exit(2);
  }
})();

const results = [];

function check(id, run) {
  try {
    const detail = run();
    results.push({ id, status: "ok", detail: detail ?? "" });
  } catch (error) {
    results.push({ id, status: "fail", detail: error.message });
  }
}

function info(id, run) {
  try {
    results.push({ id, status: "info", detail: run() ?? "" });
  } catch (error) {
    results.push({ id, status: "fail", detail: error.message });
  }
}

function fail(message) {
  throw new Error(message);
}

function expect(condition, message) {
  if (!condition) fail(message);
}

function expectEqual(actual, expected, label) {
  const left = stable(expected);
  const right = stable(actual);
  if (left === right) return;
  fail(`${label}\n  reference: ${display(left)}\n  worker:    ${display(right)}`);
}

function expectSameArray(actual, expected, label) {
  if (actual.length !== expected.length) {
    fail(`${label}: expected ${expected.length} entries, found ${actual.length}`);
  }
  for (let index = 0; index < expected.length; index += 1) {
    if (stable(actual[index]) !== stable(expected[index])) {
      fail(`${label} at position ${index}\n  reference: ${display(stable(expected[index]))}\n  worker:    ${display(stable(actual[index]))}`);
    }
  }
}

function expectSameSet(actual, expected, label) {
  const missing = expected.filter((entry) => !actual.includes(entry));
  const extra = actual.filter((entry) => !expected.includes(entry));
  expect(missing.length === 0 && extra.length === 0, `${label}: missing ${display(missing)}, extra ${display(extra)}`);
}

function display(value) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return text.length > 400 ? `${text.slice(0, 397)}...` : text;
}

function stable(value) {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${stable(value[key])}`)
      .join(",")}}`;
  }
  return JSON.stringify(value);
}

function read(...segments) {
  return fs.readFileSync(path.join(root, ...segments), "utf8");
}

function readJson(...segments) {
  return JSON.parse(read(...segments));
}

function outFile(name) {
  expect(out, "no fullboard-worker build output directory was found; run cargo check first");
  const file = path.join(out, name);
  expect(fs.existsSync(file), `missing build output ${file}; run cargo check first`);
  return JSON.parse(fs.readFileSync(file, "utf8"));
}

function resolveBuildOutput(argument) {
  if (argument) {
    const directory = path.resolve(argument);
    if (fs.existsSync(path.join(directory, "compute-events.json"))) return directory;
    fail(`${directory} is not a fullboard-worker build output directory`);
  }
  const bases = ["debug", "release"].map((profile) => path.join(root, "target", profile, "build"));
  const candidates = [];
  for (const base of bases) {
    if (!fs.existsSync(base)) continue;
    for (const entry of fs.readdirSync(base)) {
      if (!entry.startsWith("fullboard-worker-")) continue;
      const directory = path.join(base, entry, "out");
      const marker = path.join(directory, "compute-events.json");
      if (fs.existsSync(marker)) candidates.push({ directory, modified: fs.statSync(marker).mtimeMs });
    }
  }
  candidates.sort((left, right) => right.modified - left.modified);
  return candidates[0]?.directory ?? null;
}

// ---------------------------------------------------------------------------
// Reference readers
// ---------------------------------------------------------------------------

// `spec()` tables in src/webhooks/catalogue.rs:
//   spec("users.sessions", true, &["create", "delete"])
function rustSpecs() {
  const source = read("crates/fullboard/worker/src/webhooks/catalogue.rs");
  const start = source.indexOf("static SPECS");
  expect(start >= 0, "webhooks/catalogue.rs has no SPECS table");
  const block = source.slice(start, source.indexOf("];", start));
  const specs = [];
  for (const match of block.matchAll(/spec\(\s*"([^"]*)",\s*(true|false),\s*&\[([^\]]*)\],?\s*\)/gs)) {
    specs.push({
      path: match[1],
      resource: match[2] === "true",
      children: [...match[3].matchAll(/"([^"]+)"/g)].map((entry) => entry[1]),
    });
  }
  return specs;
}

// The quoted entries of a `const NAME: &[&str] = &[...]` block.
function rustStrings(file, name) {
  const source = read(file);
  const start = source.indexOf(name);
  expect(start >= 0, `${file} has no ${name}`);
  const block = source.slice(start, source.indexOf("];", start));
  return [...block.matchAll(/"([^"]+)"/g)].map((entry) => entry[1]);
}

// A `const NAME: &[(&str, &str)] = &[("a", "B"), ...]` table.
function rustPairs(file, name) {
  const source = read(file);
  const start = source.indexOf(name);
  expect(start >= 0, `${file} has no ${name}`);
  const block = source.slice(start, source.indexOf("];", start));
  return [...block.matchAll(/\(\s*"([^"]+)",\s*"([^"]*)"\s*\)/g)].map((entry) => [entry[1], entry[2]]);
}

// A `const NAME: [(&str, &str); N] = &[...]` table.
function rustArray(file, name) {
  return rustPairs(file, name);
}

function php(file) {
  return readPhp(read(file));
}

function flattenEvents(tree, prefix = "", output = new Map()) {
  const children = Object.keys(tree).filter((key) => !key.startsWith("$"));
  if (prefix) output.set(prefix, { resource: tree.$resource === true, children });
  for (const child of children) flattenEvents(tree[child], prefix ? `${prefix}.${child}` : child, output);
  return output;
}

function eventShape(tree) {
  const shape = {};
  if (tree.$resource === true) shape.$resource = true;
  for (const [key, value] of Object.entries(tree)) {
    if (!key.startsWith("$")) shape[key] = eventShape(value);
  }
  return shape;
}

function eventNode(tree, segments) {
  let node = tree;
  for (const segment of segments) node = node?.[segment];
  return node;
}

// ---------------------------------------------------------------------------
// events.php
// ---------------------------------------------------------------------------

const events = php("app/config/events.php");
const eventTree = flattenEvents(events);
const eventRoots = Object.keys(events);

check("events build output", () => {
  const built = outFile("compute-events.json");
  expectEqual(built, eventShape(events), "compute-events.json differs from app/config/events.php");
  return `${eventTree.size} nodes`;
});

check("events webhook catalogue", () => {
  const specs = rustSpecs();
  const byPath = new Map(specs.map((entry) => [entry.path, entry]));
  const root = byPath.get("");
  expect(root, "webhooks/catalogue.rs has no root spec");
  expectSameArray(root.children, eventRoots, "webhooks/catalogue.rs root children");
  expect(root.resource === false, "webhooks/catalogue.rs root spec must not be a resource");

  const nonLeaf = new Map([...eventTree].filter(([, value]) => value.children.length > 0));
  const missing = [...nonLeaf.keys()].filter((entry) => !byPath.has(entry));
  const extra = [...byPath.keys()].filter((entry) => entry && !nonLeaf.has(entry));
  expect(missing.length === 0, `webhooks/catalogue.rs is missing ${display(missing)}`);
  expect(extra.length === 0, `webhooks/catalogue.rs has entries absent from events.php: ${display(extra)}`);
  for (const [entry, value] of nonLeaf) {
    const spec = byPath.get(entry);
    expect(spec.resource === value.resource, `webhooks/catalogue.rs ${entry}: $resource should be ${value.resource}`);
    expectSameArray(spec.children, value.children, `webhooks/catalogue.rs ${entry} children`);
  }
  return `${nonLeaf.size} resource nodes`;
});

// ---------------------------------------------------------------------------
// scopes/**
// ---------------------------------------------------------------------------

function phpScopes(file) {
  const config = php(file);
  return Object.entries(config).map(([id, descriptor]) => ({
    $id: id,
    description: descriptor.description ?? "",
    category: descriptor.category ?? "",
    deprecated: descriptor.deprecated ?? false,
  }));
}

check("scopes project build output", () => {
  const reference = phpScopes("app/config/scopes/project.php");
  const built = outFile("console-project-scopes.json");
  expectSameArray(built, reference, "console-project-scopes.json differs from app/config/scopes/project.php");
  return `${reference.length} scopes`;
});

check("scopes organization build output", () => {
  const reference = phpScopes("app/config/scopes/organization.php");
  const built = outFile("console-organization-scopes.json");
  expectSameArray(built, reference, "console-organization-scopes.json differs from app/config/scopes/organization.php");
  return `${reference.length} scopes`;
});

check("scopes project key validator", () => {
  const reference = Object.keys(php("app/config/scopes/project.php"));
  const worker = rustStrings("crates/fullboard/worker/src/project/keys/scopes.rs", "PROJECT_SCOPES");
  const missing = reference.filter((entry) => !worker.includes(entry));
  const extra = worker.filter((entry) => !reference.includes(entry));
  expect(
    missing.length === 0 && extra.length === 0,
    `crates/fullboard/worker/src/project/keys/scopes.rs PROJECT_SCOPES is missing ${display(missing)} and adds ${display(extra)}; ` +
      "restore the app/config/scopes/project.php entries in their reference position",
  );
  expectSameArray(
    worker,
    reference,
    "crates/fullboard/worker/src/project/keys/scopes.rs PROJECT_SCOPES must match app/config/scopes/project.php in order",
  );
  return `${reference.length} scopes`;
});

info("scopes account and compute", () => {
  const account = Object.keys(php("app/config/scopes/account.php"));
  const compute = php("app/config/scopes/compute.php");
  return `${account.length} account scopes, ${Object.keys(compute).length} compute namespaces; no Worker catalogue embeds either list`;
});

// ---------------------------------------------------------------------------
// storage/mimes.php, inputs.php, logos.php, formats.php, outputs-auto.php
// ---------------------------------------------------------------------------

// delivery.rs and s3.rs parse mimes.php line by line: the first quoted token.
function lineMimes(source) {
  return source
    .split("\n")
    .map((line) => line.split('"')[1])
    .filter((value) => value && !value.startsWith("$"));
}

check("storage inline mimes", () => {
  const source = read("app/config/storage/mimes.php");
  const reference = php("app/config/storage/mimes.php");
  expectSameArray(lineMimes(source), reference, "delivery.rs / s3.rs line parser would read different inline MIME types");
  return `${reference.length} types`;
});

check("storage preview inputs", () => {
  const source = read("app/config/storage/inputs.php");
  const reference = Object.values(php("app/config/storage/inputs.php"));
  const parsed = source
    .split("\n")
    .map((line) => line.split('"')[3])
    .filter(Boolean);
  expectSameArray(parsed, reference, "preview.rs line parser would read different accepted input MIME types");
  return `${reference.length} types`;
});

check("storage preview logos", () => {
  const source = read("app/config/storage/logos.php");
  const reference = php("app/config/storage/logos.php");
  expect(reference.default.endsWith("/logos/none.png"), "logos.php default must be logos/none.png");
  expect(reference.default_image.endsWith("/logos/image.png"), "logos.php default_image must be logos/image.png");
  const videos = Object.entries(reference)
    .filter(([key, value]) => !key.startsWith("default") && typeof value === "string" && value.endsWith("/logos/video.png"))
    .map(([key]) => key);
  const parsed = source
    .split("\n")
    .filter((line) => line.trimStart().startsWith("'") && line.includes("/logos/video.png"))
    .map((line) => line.split("'")[1]);
  expectSameArray(parsed, videos, "preview.rs would select logos/video.png for different MIME types");
  return `${videos.length} video types`;
});

check("storage formats", () => {
  const reference = php("app/config/storage/formats.php");
  const formats = Object.fromEntries(rustArray("crates/fullboard/worker/src/s3.rs", "const FORMATS"));
  const ambiguous = rustStrings("crates/fullboard/worker/src/s3.rs", "const AMBIGUOUS");
  const missing = Object.keys(reference.extensions).filter((extension) => !(extension in formats));
  const extra = Object.keys(formats).filter((extension) => !(extension in reference.extensions));
  expect(
    missing.length === 0 && extra.length === 0,
    `crates/fullboard/worker/src/s3.rs FORMATS is missing ${display(missing)} and adds ${display(extra)}; ` +
      "keep it equal to app/config/storage/formats.php extensions",
  );
  expectEqual(formats, reference.extensions, "s3.rs FORMATS differs from app/config/storage/formats.php extensions");
  expectSameArray(ambiguous, reference.ambiguous, "s3.rs AMBIGUOUS differs from app/config/storage/formats.php ambiguous");
  return `${Object.keys(formats).length} extensions, ${ambiguous.length} ambiguous types`;
});

check("storage outputs", () => {
  const reference = Object.keys(php("app/config/storage/outputs.php"));
  const source = read("crates/utopia/image/src/options.rs");
  const start = source.indexOf("impl FromStr for OutputFormat");
  expect(start >= 0, "crates/utopia/image has no OutputFormat parser");
  const block = source.slice(start, source.indexOf("\n}", start));
  const accepted = [...block.matchAll(/"([a-z]+)"/g)].map((entry) => entry[1]);
  expectSameSet(accepted, reference, "utopia_image::OutputFormat accepts different formats than app/config/storage/outputs.php");
  return reference.join(", ");
});

check("storage negotiated outputs", () => {
  const reference = Object.keys(php("app/config/storage/outputs-auto.php"));
  const source = read("crates/fullboard/worker/src/storage/files/preview.rs");
  const start = source.indexOf("fn negotiated_output");
  expect(start >= 0, "preview.rs has no negotiated_output");
  const block = source.slice(start, source.indexOf("]", start));
  const ordered = [...block.matchAll(/OutputFormat::([A-Za-z]+)/g)].map((entry) => entry[1].toLowerCase());
  expectSameArray(ordered, reference, "preview.rs negotiated_output order differs from app/config/storage/outputs-auto.php");
  return reference.join(", ");
});

// ---------------------------------------------------------------------------
// oAuthProviders.php
// ---------------------------------------------------------------------------

const providers = php("app/config/oAuthProviders.php");
const providerActions = [
  ...read("src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/Base.php").matchAll(
    /'([a-zA-Z0-9-]+)'\s*=>\s*[A-Za-z0-9]+\\Update::class/g,
  ),
].map((entry) => entry[1]);

function publishedProviders() {
  return Object.entries(providers)
    .filter(([id, config]) => config.enabled === true && config.mock !== true && providerActions.includes(id))
    .map(([id]) => id);
}

check("oauth provider order", () => {
  const worker = rustPairs("crates/fullboard/worker/src/project/providers.rs", "PROVIDERS");
  expectSameArray(
    worker.map(([id]) => id),
    Object.keys(providers),
    "crates/fullboard/worker/src/project/providers.rs PROVIDERS order differs from app/config/oAuthProviders.php",
  );
  for (const [id, name] of worker) {
    expectEqual(name, providers[id].name, `providers.rs name for ${id}`);
  }
  return `${worker.length} providers`;
});

check("oauth project catalogue", () => {
  const built = outFile("project-oauth2-providers.json");
  expectSameArray(built.known_ids, Object.keys(providers), "project-oauth2-providers.json known_ids");
  const expected = publishedProviders();
  expectSameArray(
    built.providers.map((provider) => provider.id),
    expected,
    "project-oauth2-providers.json providers (enabled, non-mock, registered)",
  );
  const native = Object.entries(providers)
    .filter(([, config]) => config.idToken)
    .map(([id]) => id);
  expectSameSet(built.native_mock_ids, native.filter((id) => providers[id].mock === true), "project-oauth2-providers.json native_mock_ids");
  return `${expected.length} configured providers`;
});

check("oauth console catalogue", () => {
  const built = outFile("console-oauth2-providers.json");
  const expected = publishedProviders();
  expectSameArray(
    built.map((provider) => provider.$id),
    expected,
    "console-oauth2-providers.json ids (enabled, non-mock, registered)",
  );
  for (const provider of built) {
    expect(Array.isArray(provider.parameters), `console-oauth2-providers.json ${provider.$id} has no parameters array`);
    for (const parameter of provider.parameters) {
      for (const field of ["$id", "name", "example", "hint"]) {
        expect(typeof parameter[field] === "string", `console-oauth2-providers.json ${provider.$id} parameter is missing ${field}`);
      }
    }
  }
  return `${built.length} providers`;
});

check("oauth native OIDC catalogue", () => {
  const built = outFile("native-oidc-providers.json");
  const expected = Object.entries(providers)
    .filter(([, config]) => config.idToken)
    .map(([id]) => id);
  expectSameSet(Object.keys(built), expected, "native-oidc-providers.json ids");
  for (const [id, profile] of Object.entries(providers)) {
    if (!profile.idToken) continue;
    expectSameArray(built[id].issuers, profile.idToken.issuers, `native-oidc-providers.json ${id} issuers`);
    expectEqual(built[id].jwks_url, profile.idToken.jwksUrl, `native-oidc-providers.json ${id} jwks_url`);
    expectEqual(built[id].nonce_required, profile.idToken.nonceRequired ?? false, `native-oidc-providers.json ${id} nonce_required`);
    expectEqual(built[id].mock, profile.mock === true, `native-oidc-providers.json ${id} mock`);
  }
  return `${expected.length} providers`;
});

// ---------------------------------------------------------------------------
// avatars/**
// ---------------------------------------------------------------------------

function avatarTable(file) {
  return [...read(file).matchAll(/^\s*'([^']+)'\s*=>\s*\['name'\s*=>\s*'[^']*',\s*'path'\s*=>\s*__DIR__\s*\.\s*'([^']+)'\]/gm)].map(
    (entry) => ({ code: entry[1], path: entry[2].replace(/^\//, "") }),
  );
}

function rustAvatars(name) {
  const source = read("crates/fullboard/worker/src/avatars/assets.rs");
  const start = source.indexOf(`const ${name}`);
  expect(start >= 0, `avatars/assets.rs has no ${name}`);
  const block = source.slice(start, source.indexOf("];", start));
  return [...block.matchAll(/\("([^"]+)",\s*include_bytes!\("([^"]+)"\)\)/g)].map((entry) => ({
    code: entry[1],
    path: entry[2].replace(/^.*app\/config\/avatars\//, ""),
  }));
}

check("avatars catalogues", () => {
  for (const [name, file] of [
    ["BROWSERS", "app/config/avatars/browsers.php"],
    ["CREDIT_CARDS", "app/config/avatars/credit-cards.php"],
    ["FLAGS", "app/config/avatars/flags.php"],
  ]) {
    expectSameArray(rustAvatars(name), avatarTable(file), `avatars/assets.rs ${name} differs from ${file}`);
    for (const entry of avatarTable(file)) {
      expect(fs.existsSync(path.join(root, "app/config/avatars", entry.path)), `${file} points at missing ${entry.path}`);
    }
  }
  return "browsers, credit cards, flags";
});

info("avatars OS artwork", () => {
  const count = Object.keys(php("app/config/avatars/os.php")).length;
  return `${count} OS codes in app/config/avatars/os.php; neither the reference HTTP routes nor the Worker consume them`;
});

// ---------------------------------------------------------------------------
// locale/**
// ---------------------------------------------------------------------------

const localeData = readJson("crates/fullboard/worker/data/locale.json");
const codes = php("app/config/locale/codes.php");
const countries = php("app/config/locale/countries.php");
const continents = php("app/config/locale/continents.php");
const europe = php("app/config/locale/eu.php");
const currencies = php("app/config/locale/currencies.php");
const languages = php("app/config/locale/languages.php");
const phones = php("app/config/locale/phones.php");

check("locale data", () => {
  expectSameArray(localeData.codes, codes, "data/locale.json codes differ from app/config/locale/codes.php");
  expectSameArray([...localeData.countries].sort(), Object.keys(countries).sort(), "data/locale.json countries");
  expectSameArray([...localeData.continents].sort(), Object.keys(continents).sort(), "data/locale.json continents");
  expectSameArray(localeData.eu, europe, "data/locale.json eu differ from app/config/locale/eu.php");
  expectSameArray(localeData.currencies, currencies, "data/locale.json currencies differ from app/config/locale/currencies.php");
  expectSameArray(
    localeData.languages,
    languages.map(({ code, code2, name, nativeName }) => ({ code, code2, name, nativeName })),
    "data/locale.json languages differ from app/config/locale/languages.php",
  );
  expectSameArray(localeData.phones, Object.entries(phones), "data/locale.json phones differ from app/config/locale/phones.php");
  return `${codes.length} codes, ${Object.keys(countries).length} countries, ${currencies.length} currencies, ${languages.length} languages`;
});

check("locale templates", () => {
  const reference = php("app/config/locale/templates.php").email;
  const consoleTemplates = rustStrings("crates/fullboard/worker/src/console/templates.rs", "const TEMPLATES");
  const projectTemplates = rustStrings("crates/fullboard/worker/src/project/templates.rs", "pub(super) const TEMPLATES");
  expectSameArray(consoleTemplates, reference, "console/templates.rs TEMPLATES differs from app/config/locale/templates.php");
  expectSameArray(projectTemplates, reference, "project/templates.rs TEMPLATES differs from app/config/locale/templates.php");
  return reference.join(", ");
});

check("locale rendered placeholders", () => {
  const source = read("crates/fullboard/worker/src/console/templates.rs");
  const start = source.indexOf("fn config(");
  expect(start >= 0, "console/templates.rs has no config()");
  const block = source.slice(start, source.indexOf("\n}", start));
  const configs = new Map();
  let defaultConfig = null;
  for (const match of block.matchAll(/([^=]*?)=>\s*\(([A-Z]+),\s*&\[([^\]]*)\]\)/g)) {
    const placeholders = [...match[3].matchAll(/"([^"]+)"/g)].map((entry) => entry[1]);
    const names = [...match[1].matchAll(/"([A-Za-z]+)"/g)].map((entry) => entry[1]);
    const config = { file: match[2], placeholders };
    if (names.length === 0) defaultConfig = config;
    for (const template of names) configs.set(template, config);
  }
  const files = Object.fromEntries(
    [...source.matchAll(/const ([A-Z]+):[^;]*?include_str!\([\s\S]*?"([^"]+\.tpl)"\)/g)].map((entry) => [
      entry[1],
      entry[2].split("/").pop(),
    ]),
  );
  expect(Object.keys(files).length >= 5, "console/templates.rs declares fewer than five embedded templates");
  const globals = new Set(["hello", "thanks", "signature", "redirect", "otp"]);
  for (const [template, config] of configs) {
    const file = files[config.file];
    expect(file, `console/templates.rs ${template} uses an unknown template constant ${config.file}`);
    const placeholders = new Set(
      [...read(`app/config/locale/templates/${file}`).matchAll(/{{([A-Za-z]+)}}/g)].map((entry) => entry[1]),
    );
    for (const placeholder of config.placeholders) {
      expect(placeholders.has(placeholder), `console/templates.rs ${template} passes {{${placeholder}}}, absent from ${file}`);
    }
    for (const placeholder of placeholders) {
      expect(
        config.placeholders.includes(placeholder) || globals.has(placeholder),
        `console/templates.rs ${template} never fills {{${placeholder}}} from ${file}`,
      );
    }
  }
  expect(defaultConfig?.file === "INNER", "console/templates.rs default template must use email-inner-base.tpl");
  return `${configs.size + (defaultConfig ? 1 : 0)} templates`;
});

check("locale mail translations", () => {
  const templates = php("app/config/locale/templates.php").email;
  const geo = outFile("geo-translations.json");
  const translationDir = path.join(root, "app/config/locale/translations");
  const files = fs.readdirSync(translationDir).filter((entry) => entry.endsWith(".json"));
  const english = JSON.parse(fs.readFileSync(path.join(translationDir, "en.json"), "utf8"));
  const used = Object.keys(english).filter(
    (key) => key.startsWith("emails.") && templates.some((template) => key.startsWith(`emails.${template}.`)),
  );
  expect(used.length > 0, "app/config/locale/translations/en.json has no mail strings for the published templates");
  for (const key of used) {
    expect(geo.en?.[key] !== undefined, `geo-translations.json en is missing ${key}; build.rs drops a key console/templates.rs renders`);
  }
  let dropped = [];
  for (const file of files) {
    const locale = file.replace(/\.json$/, "");
    const dictionary = JSON.parse(fs.readFileSync(path.join(translationDir, file), "utf8"));
    for (const key of used) {
      if (dictionary[key] !== undefined && geo[locale]?.[key] === undefined) dropped.push(`${locale}:${key}`);
    }
  }
  expect(
    dropped.length === 0,
    `geo-translations.json drops ${dropped.length} translated mail strings, so the console template preview falls back to English: ${display(dropped.slice(0, 6))}`,
  );
  return `${used.length} mail strings across ${files.length} locales`;
});

// ---------------------------------------------------------------------------
// Remaining embedded catalogues
// ---------------------------------------------------------------------------

check("auth methods", () => {
  const reference = php("app/config/auth.php");
  const source = read("crates/fullboard/worker/src/project/model.rs");
  const block = source.slice(source.indexOf("const AUTH_METHODS"), source.indexOf("];", source.indexOf("const AUTH_METHODS")));
  const worker = [...block.matchAll(/\("([^"]+)",\s*"([^"]+)",\s*(true|false)\)/g)].map((entry) => ({
    key: entry[1],
    model: entry[2],
    enabled: entry[3] === "true",
  }));
  expectSameArray(
    worker.map((entry) => [entry.key, entry.model]),
    Object.entries(reference).map(([key, config]) => [key, config.key]),
    "project/model.rs AUTH_METHODS differs from app/config/auth.php",
  );
  for (const entry of worker) {
    expectEqual(entry.enabled, reference[entry.key].enabled, `project/model.rs AUTH_METHODS enabled flag for ${entry.key}`);
  }
  return `${worker.length} methods`;
});

check("optional services", () => {
  const reference = php("app/config/services.php");
  const expected = Object.entries(reference)
    .filter(([, config]) => config.optional === true)
    .map(([key]) => key);
  const worker = rustStrings("crates/fullboard/worker/src/project/model.rs", "OPTIONAL_SERVICES");
  expectSameArray(worker, expected, "project/model.rs OPTIONAL_SERVICES differs from app/config/services.php");
  return `${worker.length} services`;
});

check("protocols", () => {
  const reference = Object.keys(php("app/config/protocols.php"));
  const worker = rustStrings("crates/fullboard/worker/src/project/model.rs", "PROTOCOLS");
  expectSameArray(worker, reference, "project/model.rs PROTOCOLS differs from app/config/protocols.php");
  return reference.join(", ");
});

check("video codecs", () => {
  const reference = php("app/config/videos-codecs.php");
  const source = read("crates/fullboard/worker/src/videos/model.rs");
  const block = source.slice(source.indexOf("const CODECS"), source.indexOf("];", source.indexOf("const CODECS")));
  const worker = [...block.matchAll(/Codec \{ id: "([^"]+)", name: "([^"]+)", enabled: (true|false), outputs: &\[([^\]]*)\] \}/g)].map(
    (entry) => ({
      id: entry[1],
      name: entry[2],
      enabled: entry[3] === "true",
      outputs: [...entry[4].matchAll(/"([^"]+)"/g)].map((output) => output[1]),
    }),
  );
  expectSameArray(
    worker,
    Object.entries(reference).map(([id, codec]) => ({ id, name: codec.name, enabled: codec.enabled, outputs: codec.outputs })),
    "videos/model.rs CODECS differs from app/config/videos-codecs.php",
  );
  return `${worker.length} codecs`;
});

check("alert opt-out", () => {
  const reference = Object.entries(php("app/config/alerts.php").types)
    .filter(([, type]) => type.optOut === true)
    .map(([type]) => type);
  const source = read("crates/fullboard/worker/src/console/alerts.rs");
  const block = source.slice(source.indexOf("fn allows_type_opt_out"), source.indexOf("\n}", source.indexOf("fn allows_type_opt_out")));
  const worker = [...block.matchAll(/kind\s*==\s*"([^"]+)"/g)].map((entry) => entry[1]);
  expectSameArray(worker, reference, "console/alerts.rs allows_type_opt_out differs from app/config/alerts.php types");
  return reference.join(", ");
});

// ---------------------------------------------------------------------------
// Platform types and schemes (src/Appwrite/Network/Platform.php)
// ---------------------------------------------------------------------------

check("platform types", () => {
  const reference = read("src/Appwrite/Network/Platform.php");
  const deprecated = Object.fromEntries(
    [...reference.matchAll(/'([a-z-]+)'\s*=>\s*self::TYPE_(WEB|APPLE|ANDROID|WINDOWS|LINUX)/g)].map((entry) => [
      entry[1],
      entry[2].toLowerCase(),
    ]),
  );
  expect(Object.keys(deprecated).length > 0, "Platform.php has no deprecated type map");
  const worker = Object.fromEntries(rustPairs("crates/fullboard/worker/src/project/platforms.rs", "const DEPRECATED"));
  for (const [label, kind] of Object.entries(deprecated)) {
    expectEqual(worker[label], kind, `project/platforms.rs DEPRECATED maps ${label} to the wrong type`);
  }
  const types = [...reference.matchAll(/public const (?:string )?TYPE_(WEB|APPLE|ANDROID|WINDOWS|LINUX) = '([a-z]+)'/g)].map(
    (entry) => entry[2],
  );
  const parsed = [...read("crates/fullboard/worker/src/project/platforms.rs").matchAll(/"([a-z]+)" => Some\(Self::/g)].map(
    (entry) => entry[1],
  );
  expectSameSet(parsed, types, "project/platforms.rs Kind::parse platform types");
  return `${Object.keys(deprecated).length} deprecated labels, ${types.length} types`;
});

check("origin schemes", () => {
  const reference = read("src/Appwrite/Network/Platform.php");
  const constants = Object.fromEntries(
    [...reference.matchAll(/public const (?:string )?SCHEME_([A-Z_]+) = '([a-z-]+)'/g)].map((entry) => [entry[1], entry[2]]),
  );
  const named = Object.fromEntries(
    [...reference.matchAll(/self::SCHEME_([A-Z_]+)\s*=>\s*'([^']+)'/g)].map((entry) => [entry[1], entry[2]]),
  );
  expect(Object.keys(named).length > 0, "Platform.php has no scheme name map");
  const expected = Object.fromEntries(
    Object.entries(named).map(([constant, name]) => [constants[constant], name]),
  );
  expect(Object.values(expected).every(Boolean), "Platform.php names a scheme constant without a value");

  const source = read("crates/fullboard/worker/src/origin.rs");
  const start = source.indexOf("fn denial");
  expect(start >= 0, "origin.rs has no denial()");
  const worker = {};
  for (const match of source.slice(start).matchAll(/((?:"[a-z-]+"\s*\|\s*)*"[a-z-]+")\s*=>\s*"([^"]+)"/g)) {
    for (const scheme of [...match[1].matchAll(/"([a-z-]+)"/g)].map((entry) => entry[1])) {
      worker[scheme] = match[2];
    }
  }
  expectEqual(worker, expected, "origin.rs scheme names differ from src/Appwrite/Network/Platform.php");
  return `${Object.keys(expected).length} schemes`;
});

// ---------------------------------------------------------------------------
// Minimal PHP literal reader
// ---------------------------------------------------------------------------

function readPhp(source) {
  const tokens = tokenize(source);
  let index = 0;
  const variables = new Map();
  const peek = (offset = 0) => tokens[index + offset];
  const next = () => tokens[index++];
  const expectToken = (type, value) => {
    const token = next();
    if (!token || token.type !== type || (value !== undefined && token.value !== value)) {
      fail(`PHP parser expected ${type}${value === undefined ? "" : ` ${value}`} at ${token?.at ?? "EOF"}`);
    }
    return token;
  };

  function parseValue() {
    let value = parsePrimary();
    while (peek()?.type === "punct" && peek().value === ".") {
      next();
      value = `${phpText(value)}${phpText(parsePrimary())}`;
    }
    return value;
  }

  function phpText(value) {
    return value && typeof value === "object" && "$expr" in value ? value.$expr : String(value);
  }

  function parsePrimary() {
    const token = peek();
    if (!token) fail("PHP parser reached end of source");
    if (token.type === "punct" && token.value === "[") {
      next();
      return parseArray("]");
    }
    if (token.type === "ident" && token.value.toLowerCase() === "array") {
      next();
      expectToken("punct", "(");
      return parseArray(")");
    }
    if (token.type === "string") {
      next();
      return token.value;
    }
    if (token.type === "number") {
      next();
      return token.value;
    }
    if (token.type === "variable") {
      next();
      expect(variables.has(token.value), `unknown PHP variable $${token.value}`);
      return variables.get(token.value);
    }
    if (token.type === "ident") {
      next();
      const lowered = token.value.toLowerCase();
      if (lowered === "true") return true;
      if (lowered === "false") return false;
      if (lowered === "null") return null;
      let text = token.value;
      while (peek() && peek().type === "punct" && ["::", "\\", "("].includes(peek().value)) {
        if (peek().value === "(") {
          let depth = 0;
          while (peek()) {
            const current = next();
            text += current.value;
            if (current.value === "(") depth += 1;
            if (current.value === ")") {
              depth -= 1;
              if (depth === 0) break;
            }
          }
        } else {
          text += next().value;
          if (peek()?.type === "ident") text += next().value;
        }
      }
      return { $expr: text };
    }
    if (token.type === "punct" && token.value === "-" && peek(1)?.type === "number") {
      next();
      return -next().value;
    }
    fail(`unsupported PHP value ${token.type} ${token.value}`);
  }

  function parseArray(close) {
    const entries = [];
    while (true) {
      const token = peek();
      if (!token) fail("unterminated PHP array");
      if (token.type === "punct" && token.value === close) {
        next();
        break;
      }
      const first = parseValue();
      if (peek()?.type === "punct" && peek().value === "=>") {
        next();
        entries.push([first, parseValue()]);
      } else {
        entries.push([null, first]);
      }
      if (peek()?.type === "punct" && peek().value === ",") {
        next();
      } else if (!(peek()?.type === "punct" && peek().value === close)) {
        fail(`PHP parser expected , or ${close} at ${peek()?.at ?? "EOF"}`);
      }
    }
    if (!entries.some(([key]) => key !== null)) return entries.map(([, value]) => value);
    const object = {};
    let auto = 0;
    for (const [key, value] of entries) object[String(key === null ? auto++ : key)] = value;
    return object;
  }

  let returned;
  while (index < tokens.length) {
    const token = peek();
    if (token.type === "variable" && peek(1)?.value === "=") {
      const name = next().value;
      next();
      variables.set(name, parseValue());
      if (peek()?.value === ";") next();
      continue;
    }
    if (token.type === "ident" && token.value === "return") {
      next();
      returned = parseValue();
      break;
    }
    index += 1;
  }
  expect(returned !== undefined, "PHP file has no return statement");
  return returned;
}

function tokenize(source) {
  const tokens = [];
  let index = 0;
  let line = 1;
  while (index < source.length) {
    const character = source[index];
    if (character === "\n") {
      line += 1;
      index += 1;
      continue;
    }
    if (character === " " || character === "\t" || character === "\r") {
      index += 1;
      continue;
    }
    if (character === "/" && source[index + 1] === "/") {
      while (index < source.length && source[index] !== "\n") index += 1;
      continue;
    }
    if (character === "#" && source[index + 1] !== "[") {
      while (index < source.length && source[index] !== "\n") index += 1;
      continue;
    }
    if (character === "/" && source[index + 1] === "*") {
      index += 2;
      while (index < source.length && !(source[index] === "*" && source[index + 1] === "/")) {
        if (source[index] === "\n") line += 1;
        index += 1;
      }
      index += 2;
      continue;
    }
    if (character === "'" || character === '"') {
      const quote = character;
      index += 1;
      let value = "";
      while (index < source.length) {
        const current = source[index];
        if (current === "\\") {
          const escaped = source[index + 1];
          if (escaped === undefined) fail("unterminated PHP escape");
          if (quote === "'") {
            value += escaped === "'" || escaped === "\\" ? escaped : `\\${escaped}`;
          } else if ("nrtvef\\\"$".includes(escaped)) {
            value += unescapePhp(escaped);
          } else {
            value += `\\${escaped}`;
          }
          index += 2;
          continue;
        }
        if (current === quote) {
          index += 1;
          break;
        }
        if (current === "\n") line += 1;
        value += current;
        index += 1;
      }
      tokens.push({ type: "string", value, at: line });
      continue;
    }
    if (/[0-9]/.test(character) || (character === "." && /[0-9]/.test(source[index + 1] ?? ""))) {
      const match = /^(?:[0-9][0-9_]*)(?:\.[0-9][0-9_]*)?(?:[eE][+-]?[0-9]+)?/.exec(source.slice(index));
      if (!match) fail(`invalid PHP number at line ${line}`);
      tokens.push({ type: "number", value: Number(match[0].replaceAll("_", "")), at: line });
      index += match[0].length;
      continue;
    }
    if (/[A-Za-z_\\]/.test(character)) {
      let raw = "";
      while (index < source.length && /[A-Za-z0-9_\\]/.test(source[index])) {
        raw += source[index];
        index += 1;
      }
      tokens.push({ type: "ident", value: raw, at: line });
      continue;
    }
    if (character === "$") {
      index += 1;
      let raw = "";
      while (index < source.length && /[A-Za-z0-9_]/.test(source[index])) {
        raw += source[index];
        index += 1;
      }
      tokens.push({ type: "variable", value: raw, at: line });
      continue;
    }
    let matched = false;
    for (const puncture of ["=>", "::", "->", "??", "&&", "||", "==", "!="]) {
      if (source.startsWith(puncture, index)) {
        tokens.push({ type: "punct", value: puncture, at: line });
        index += puncture.length;
        matched = true;
        break;
      }
    }
    if (matched) continue;
    if ("[](){},;=.:+-*/%<>!&|?".includes(character)) {
      tokens.push({ type: "punct", value: character, at: line });
      index += 1;
      continue;
    }
    fail(`unexpected PHP character ${JSON.stringify(character)} at line ${line}`);
  }
  return tokens;
}

function unescapePhp(character) {
  return { n: "\n", r: "\r", t: "\t", v: "\v", e: "\x1b", f: "\f", "\\": "\\", '"': '"', $: "$" }[character] ?? character;
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

const failed = results.filter((entry) => entry.status === "fail");
const width = Math.max(...results.map((entry) => entry.id.length));
console.log(`config coverage: ${results.length} checks, ${failed.length} failed`);
console.log(`reference: ${root}`);
console.log(`build output: ${out ?? "not found (checks that need it fail)"}`);
for (const entry of results) {
  const label = entry.status === "ok" ? "ok  " : entry.status === "info" ? "info" : "FAIL";
  console.log(`  ${label} ${entry.id.padEnd(width)}  ${entry.detail}`);
}
if (failed.length > 0) {
  console.log("\nFailures name the reference catalogue and the Worker consumer that must change.");
  process.exitCode = 1;
}