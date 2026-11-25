// VCS proof: installation CRUD, provider repository browsing against a stub
// provider, webhook verification and cross-project isolation.
//
// Usage, from the repository root, after building the Worker:
//
//   node crates/fullboard/migration/fixtures/vcs-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-vcs-state
//
// A fresh persistence directory is expected: the proof applies the D1
// migrations itself. The second argument is the directory Miniflare keeps its
// D1/R2 state in.

import assert from "node:assert/strict";
import { createHash, createHmac, generateKeyPairSync, sign as signEd25519 } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node vcs-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const projectA = "vcs-project-a";
const projectB = "vcs-project-b";
const keyA = "standard_vcs_proof_project_a";
const keyB = "standard_vcs_proof_project_b";
const keyReadOnly = "standard_vcs_proof_read_only";
const stamp = "2026-01-01T00:00:00.000+00:00";
const githubSecret = "synthetic-github-webhook-secret";
const gitlabSecret = "synthetic-gitlab-webhook-token";
const giteaSecret = "synthetic-gitea-webhook-secret";
const bitbucketSecret = "synthetic-bitbucket-webhook-secret";
const consoleSecret = "synthetic-console-session-secret";
const foreignSession = "vcs-proof-foreign-session";
const limitedSession = "vcs-proof-limited-session";
const ownerSession = "vcs-proof-owner-session";
const passed = (scenario) => scenarios.push({ id: "vcs-proof:" + scenario, status: "passed" });
const scenarios = [];

const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const privatePem = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
const { publicKey: entirePublicKey, privateKey: entirePrivateKey } = generateKeyPairSync("ed25519");
const entireJwk = entirePublicKey.export({ format: "jwk" });

function b64url(value) {
  return Buffer.from(value).toString("base64url");
}

function entireToken(claims) {
  const header = { alg: "EdDSA", kid: "entire-proof-key", typ: "JWT" };
  const signingInput = b64url(JSON.stringify(header)) + "." + b64url(JSON.stringify(claims));
  const signature = signEd25519(null, Buffer.from(signingInput), entirePrivateKey);
  return signingInput + "." + signature.toString("base64url");
}

const repository = {
  id: 555,
  name: "widgets",
  full_name: "acme/widgets",
  owner: { login: "acme" },
  private: false,
  default_branch: "main",
  pushed_at: "2026-01-02T00:00:00Z",
};

const packageJson = JSON.stringify({
  name: "widgets",
  dependencies: { next: "15.0.0", react: "19.0.0" },
});

const json = (body, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

let redirectProviderCalls = false;
let evilRedirectHits = 0;
let gitlabChallenge = "";
let gitlabVerifier = "";
let gitlabPkceValid = false;
let gitlabRefreshes = 0;
let gitlabArchiveAuthorization = "";
let githubArchiveAuthorization = "";
let giteaArchiveAuthorization = "";
let bitbucketArchiveAuthorization = "";

// A minimal single-root tar.gz is what a hosted provider archive looks like to
// `normalize_remote_source` (one top-level directory, stripped before build).
function tarball(files) {
  const blocks = [];
  for (const [name, content] of Object.entries(files)) {
    const data = Buffer.from(content);
    const header = Buffer.alloc(512);
    header.write(name, 0);
    header.write("0000644\0", 100);
    header.write("0000000\0", 108);
    header.write("0000000\0", 116);
    header.write(data.length.toString(8).padStart(11, "0") + "\0", 124);
    header.write("00000000000\0", 136);
    header.write("        ", 148);
    header.write("0", 156);
    header.write("ustar\0", 257);
    header.write("00", 263);
    header.write("proof", 265);
    header.write("proof", 297);
    let sum = 0;
    for (const byte of header) sum += byte;
    header.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
    blocks.push(header, data, Buffer.alloc((512 - (data.length % 512)) % 512));
  }
  blocks.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(blocks));
}

const repositoryArchive = tarball({
  "widgets-proof/src/index.js": "export default { fetch: () => new Response('proof') };\n",
  "widgets-proof/package.json": packageJson,
});

const archiveResponse = () =>
  new Response(repositoryArchive, { status: 200, headers: { "content-type": "application/x-gzip" } });

function outbound(request) {
  const url = new URL(request.url);
  const path = decodeURIComponent(url.pathname);
  const method = request.method;
  if (url.host === "evil.example") {
    evilRedirectHits += 1;
    return json({ leaked: true });
  }
  if (url.host === "entire.example" && path === "/.well-known/jwks.json") {
    return json({ keys: [{ ...entireJwk, kid: "entire-proof-key", use: "sig", alg: "EdDSA" }] });
  }
  if (url.host === "gitlab.example") {
    if (method === "POST" && path === "/oauth/token") {
      if (url.searchParams.get("grant_type") === "refresh_token") {
        gitlabRefreshes += 1;
        return json({ access_token: "gloas_refreshed", refresh_token: "glrefresh_proof_2", expires_in: 3600 });
      }
      gitlabVerifier = url.searchParams.get("code_verifier") || "";
      gitlabPkceValid =
        gitlabChallenge !== "" &&
        createHash("sha256").update(gitlabVerifier).digest("base64url") === gitlabChallenge;
      return json({ access_token: "gloas_proof", refresh_token: "glrefresh_proof", expires_in: 3600 });
    }
    if (path.includes("/repository/archive.tar.gz")) {
      gitlabArchiveAuthorization = request.headers.get("authorization") || "";
      return archiveResponse();
    }
    if (path === "/oauth/userinfo" || path === "/api/v4/oauth/userinfo" || path === "/api/v4/user") {
      return json({ sub: "gl-user-1", preferred_username: "acme", name: "GitLab Proof" });
    }
    if (path.startsWith("/api/v4/groups/acme/projects")) {
      return new Response("group not found", { status: 404 });
    }
    if (path === "/api/v4/projects") {
      const page = Number(url.searchParams.get("page") || "1");
      const perPage = Number(url.searchParams.get("per_page") || "20");
      const repo = (id, name, namespace) => ({
        id,
        name,
        namespace: { path: namespace, full_path: namespace },
        visibility: "private",
        default_branch: "main",
        last_activity_at: "2026-01-02T00:00:00Z",
      });
      if (page === 1) {
        const items = [repo(9001, "gl-one", "acme")];
        for (let index = 1; index < perPage; index += 1) {
          items.push(repo(9100 + index, "foreign-" + index, "other"));
        }
        return json(items);
      }
      if (page === 2) {
        return json([repo(9002, "gl-two", "acme"), repo(9003, "gl-three", "acme")]);
      }
      return json([]);
    }
    if (path.includes("/repository/tree")) {
      return json([]);
    }
    if (path.includes("/languages")) {
      return json({ Ruby: 100 });
    }
  }
  if (url.host === "gitea.example") {
    if (method === "POST" && path === "/login/oauth/access_token") {
      return json({ access_token: "gtoas_proof", refresh_token: "gtrefresh_proof", expires_in: 3600 });
    }
    if (path === "/api/v1/user") {
      return json({ id: 7, login: "acme" });
    }
    if (path.startsWith("/api/v1/repos/acme/widgets/archive/")) {
      giteaArchiveAuthorization = request.headers.get("authorization") || "";
      return archiveResponse();
    }
  }
  if (url.host === "bitbucket.org") {
    if (method === "POST" && path === "/site/oauth2/access_token") {
      return json({ access_token: "bboas_proof", refresh_token: "bbrefresh_proof", expires_in: 3600 });
    }
    if (path.startsWith("/acme/repo-bb/get/")) {
      bitbucketArchiveAuthorization = request.headers.get("authorization") || "";
      return archiveResponse();
    }
  }
  if (url.host === "api.bitbucket.org") {
    if (path === "/2.0/user") {
      return json({
        uuid: "{proof-bitbucket-user}",
        display_name: "Bitbucket Proof",
        links: { avatar: { href: "https://bitbucket.org/account/proof/avatar/32/" } },
      });
    }
    if (path === "/2.0/user/workspaces") {
      return json({ values: [{ slug: "acme", workspace: { slug: "acme" } }] });
    }
  }
  if (url.host === "api.github.com") {
    if (redirectProviderCalls && method === "POST" && path === "/app/installations/42/access_tokens") {
      return new Response(null, { status: 302, headers: { location: "https://evil.example/token" } });
    }
    if (method === "POST" && path === "/app/installations/42/access_tokens") {
      return json({ token: "ghs_synthetic", expires_at: "2026-01-01T01:00:00Z" });
    }
    if (path === "/app/installations/42") {
      return json({ id: 42, repository_selection: "selected", account: { login: "acme" } });
    }
    if (path === "/repositories/555") {
      return json(repository);
    }
    if (path === "/installation/repositories") {
      return json({ total_count: 1, repositories: [repository] });
    }
    if (path === "/search/repositories") {
      return json({ total_count: 1, items: [repository] });
    }
    if (path === "/repos/acme/widgets") {
      return json(repository);
    }
    if (method === "GET" && path.startsWith("/repos/acme/widgets/tarball/")) {
      githubArchiveAuthorization = request.headers.get("authorization") || "";
      return archiveResponse();
    }
    if (path === "/repos/acme/widgets/branches") {
      return json([{ name: "main" }, { name: "release/1.0" }]);
    }
    if (path === "/repos/acme/widgets/languages") {
      return json({ JavaScript: 1200 });
    }
    if (path === "/repos/acme/widgets/contents") {
      return json([
        { name: "package.json", path: "package.json", type: "file", size: packageJson.length },
        { name: ".env.example", path: ".env.example", type: "file", size: 32 },
        { name: "next.config.js", path: "next.config.js", type: "file", size: 18 },
        { name: "src", path: "src", type: "dir", size: 0 },
      ]);
    }
    if (path === "/repos/acme/widgets/contents/package.json") {
      return json({ encoding: "base64", content: Buffer.from(packageJson).toString("base64") });
    }
    if (path === "/repos/acme/widgets/contents/.env.example") {
      return json({
        encoding: "base64",
        content: Buffer.from("PORT=3000\nAPI_URL=https://example.test\n").toString("base64"),
      });
    }
    if (path === "/repos/acme/widgets/contents/next.config.js") {
      return json({ encoding: "base64", content: Buffer.from("export default {};\n").toString("base64") });
    }
    if (method === "POST" && path === "/orgs/acme/repos") {
      return json({ ...repository, id: 556, name: "created-by-proof" });
    }
    if (path === "/repos/acme/widgets/pulls/7") {
      return json({
        number: 7,
        head: { ref: "feature/proof", sha: "abcdef123456" },
        base: { ref: "main" },
        html_url: "https://github.com/acme/widgets/pull/7",
      });
    }
    if (path === "/repos/acme/widgets/commits/abcdef123456") {
      return json({
        html_url: "https://github.com/acme/widgets/commit/abcdef123456",
        commit: { author: { name: "Proof Author", email: "proof@example.test" }, message: "Proof commit" },
      });
    }
    if (path === "/repos/acme/widgets/pulls/7/files") {
      return json([{ filename: "src/index.js" }, { filename: "old.js", previous_filename: "renamed.js" }]);
    }
  }
  return json({ message: "unexpected provider request", path, method }, 404);
}

const options = () =>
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
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000001" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "vcs-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPENSSL_KEY_V1: "synthetic-vcs-proof-instance-key",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_CONSOLE_URL: "http://127.0.0.1",
      _APP_VCS_GITHUB_APP_NAME: "appwrite",
      _APP_VCS_GITHUB_APP_ID: "123",
      _APP_VCS_GITHUB_PRIVATE_KEY: privatePem,
      _APP_VCS_GITHUB_CLIENT_ID: "github-client",
      _APP_VCS_GITHUB_CLIENT_SECRET: "github-secret",
      _APP_VCS_GITHUB_WEBHOOK_SECRET: githubSecret,
      _APP_VCS_GITLAB_CLIENT_ID: "gitlab-client",
      _APP_VCS_GITLAB_CLIENT_SECRET: "gitlab-secret",
      _APP_VCS_GITLAB_WEBHOOK_SECRET: gitlabSecret,
      _APP_VCS_GITLAB_ENDPOINT: "https://gitlab.example",
      _APP_VCS_GITEA_ENDPOINT: "https://gitea.example",
      _APP_VCS_GITEA_CLIENT_ID: "gitea-client",
      _APP_VCS_GITEA_CLIENT_SECRET: "gitea-secret",
      _APP_VCS_GITEA_WEBHOOK_SECRET: giteaSecret,
      _APP_VCS_BITBUCKET_CLIENT_ID: "bitbucket-client",
      _APP_VCS_BITBUCKET_CLIENT_SECRET: "bitbucket-secret",
      _APP_VCS_BITBUCKET_WEBHOOK_SECRET: bitbucketSecret,
      _APP_VCS_ENTIRE_PLUGIN: "plugin-proof",
      _APP_VCS_ENTIRE_PRIVATE_KEY: "synthetic-entire-private-key",
      _APP_VCS_ENTIRE_ISSUER: "https://entire.example",
      _APP_VCS_ENTIRE_ENDPOINT: "https://entire.example",
    },
    outboundService: outbound,
  });

// D1's `exec()` runs one statement batch per line, so a multi-line statement
// is rejected. Strip SQL comments and fold the file onto one line; SQLite then
// executes every semicolon-separated statement, including trigger bodies.
function foldSql(sql) {
  let folded = "";
  let quote = "";
  for (let index = 0; index < sql.length; index += 1) {
    const character = sql[index];
    if (quote) {
      folded += character;
      if (character === quote) {
        if (sql[index + 1] === quote) {
          folded += sql[index + 1];
          index += 1;
        } else {
          quote = "";
        }
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      folded += character;
      continue;
    }
    if (character === "-" && sql[index + 1] === "-") {
      while (index < sql.length && sql[index] !== "\n") {
        index += 1;
      }
      folded += " ";
      continue;
    }
    folded += character === "\n" || character === "\r" ? " " : character;
  }
  return folded;
}

async function migrate(db) {
  const migrations = resolve(here, "../../worker/migrations");
  for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
    await db.exec(foldSql(readFileSync(resolve(migrations, file), "utf8")));
  }
}

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

async function seed(db) {
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(projectA),
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(projectB),
    db
      .prepare("UPDATE platform_projects SET project_metadata=? WHERE id=?")
      .bind(
        JSON.stringify({ teamId: "team-a", $permissions: ['read("team:team-a/owner")'] }),
        projectA,
      ),
    db
      .prepare("UPDATE platform_projects SET project_metadata=? WHERE id=?")
      .bind(
        JSON.stringify({ teamId: "team-b", $permissions: ['read("team:team-b/owner")'] }),
        projectB,
      ),
    db.prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)").bind("console", "team-a", "Team A", stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)").bind("console", "team-b", "Team B", stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)").bind(projectA, "team-a", "Team A", stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)").bind("console", "console-owner", "{}"),
    db.prepare("INSERT OR IGNORE INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)").bind("console", "console-foreign", "{}"),
    db.prepare("INSERT OR IGNORE INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)").bind(projectA, "limited-a", "{}"),
    db.prepare("INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?, ?,1,?,?,?,?)").bind("console", "member-owner", "team-a", "console-owner", JSON.stringify(["owner"]), stamp, stamp, stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?, ?,1,?,?,?,?)").bind("console", "member-foreign", "team-b", "console-foreign", JSON.stringify(["owner"]), stamp, stamp, stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?, ?,1,?,?,?,?)").bind(projectA, "member-limited", "team-a", "limited-a", JSON.stringify(["developer"]), stamp, stamp, stamp, stamp),
    db.prepare("INSERT OR IGNORE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)").bind("console", "console-owner", ownerSession, digest(consoleSecret), Date.now(), Date.now() + 86_400_000),
    db.prepare("INSERT OR IGNORE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)").bind("console", "console-foreign", foreignSession, digest(consoleSecret), Date.now(), Date.now() + 86_400_000),
    db.prepare("INSERT OR IGNORE INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)").bind(projectA, "limited-a", limitedSession, digest(consoleSecret), Date.now(), Date.now() + 86_400_000),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(projectA, digest(keyA), JSON.stringify(["vcs.read", "vcs.write"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(projectA, digest(keyReadOnly), JSON.stringify(["vcs.read"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(projectB, digest(keyB), JSON.stringify(["vcs.read", "vcs.write"])),
  ]);
  const installation = db.prepare(
    "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization," +
      "personal,access_token,refresh_token,access_token_expiry_ms,review_new_repositories,created_at,updated_at) " +
      "VALUES(?,?,?,?,?,?, '', '', NULL, 0, ?, ?)",
  );
  await installation.bind(projectA, "install-a", "github", "42", "acme", 0, stamp, stamp).run();
  await installation.bind(projectB, "install-b", "github", "99", "beta", 0, stamp, stamp).run();
  await installation.bind(projectA, "install-gitlab", "gitlab", "gl-1", "acme", 1, stamp, stamp).run();
  await installation.bind(projectA, "install-gitea", "gitea", "gt-1", "acme", 1, stamp, stamp).run();
  await installation.bind(projectA, "install-bitbucket", "bitbucket", "bb-1", "acme", 1, stamp, stamp).run();
  await installation.bind(projectB, "install-extra", "gitlab", "gl-2", "beta", 1, stamp, stamp).run();
  const link = db.prepare(
    "INSERT INTO platform_vcs_repositories(project_id,id,installation_id,provider_repository_id," +
      "resource_type,resource_id,provider_pull_request_ids,strength,created_at,updated_at) " +
      "VALUES(?,?,?,?,?,?, '[]', 'normal', ?, ?)",
  );
  await link.bind(projectA, "link-a", "install-a", "555", "function", "fn-a", stamp, stamp).run();
  await link.bind(projectA, "link-gitlab", "install-gitlab", "1001", "function", "fn-gl", stamp, stamp).run();
  await link.bind(projectA, "link-gitea", "install-gitea", "1002", "site", "site-gt", stamp, stamp).run();
  await link.bind(projectA, "link-bb", "install-bitbucket", "acme/repo-bb", "function", "fn-bb", stamp, stamp).run();
  await link.bind(projectB, "link-b", "install-b", "777", "function", "fn-b", stamp, stamp).run();
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,document) VALUES(?,?,?,'1',?)",
    )
    .bind(
      projectA,
      "function",
      "fn-a",
      computeDocument({
        name: "fn-a",
        runtime: "node-22",
        entrypoint: "src/index.js",
        installationId: "install-a",
        providerRepositoryId: "555",
        providerRepositoryName: "widgets",
        providerRepositoryOwner: "acme",
        providerBranch: "main",
      }),
    )
    .run();
}

function computeDocument(fields) {
  return JSON.stringify({
    name: "",
    runtime: "",
    buildRuntime: "",
    entrypoint: "",
    commands: "",
    installCommand: "",
    buildCommand: "",
    outputDirectory: "",
    startCommand: "",
    adapter: "",
    fallbackFile: "",
    installationId: "",
    providerRepositoryId: "",
    providerRepositoryName: "",
    providerRepositoryOwner: "",
    providerRepositoryUrl: "",
    providerBranch: "",
    providerBranchUrl: "",
    providerRootDirectory: "",
    latestDeploymentId: "",
    latestDeploymentCreatedAt: "",
    latestDeploymentStatus: "",
    vars: [],
    execute: [],
    events: [],
    ...fields,
  });
}

async function insertResource(project, kind, id, fields) {
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,document) VALUES(?,?,?,'1',?)",
    )
    .bind(project, kind, id, computeDocument(fields))
    .run();
}

async function insertLink(project, id, installation, repository, kind, resource) {
  await db
    .prepare(
      "INSERT INTO platform_vcs_repositories(project_id,id,installation_id,provider_repository_id," +
        "resource_type,resource_id,provider_pull_request_ids,strength,created_at,updated_at) " +
        "VALUES(?,?,?,?,?,?, '[]', 'normal', ?, ?)",
    )
    .bind(project, id, installation, repository, kind, resource, stamp, stamp)
    .run();
}

const runtime = new Miniflare(options());
let db;
const request = async (
  path,
  { method = "GET", project = projectA, key = keyA, session, admin = false, body, headers = {}, parse = true } = {},
) => {
  const merged = { "x-appwrite-project": project, ...headers };
  if (key) {
    merged["x-appwrite-key"] = key;
  }
  if (session) {
    const sessionUser =
      session === ownerSession ? "console-owner" : session === foreignSession ? "console-foreign" : "limited-a";
    const credential = Buffer.from(
      JSON.stringify({ id: sessionUser, secret: consoleSecret, sessionId: session }),
    ).toString("base64");
    merged["x-appwrite-session"] = credential;
    const sessionProject = session === limitedSession ? project : "console";
    merged.cookie = `a_session_${sessionProject}=${encodeURIComponent(credential)}`;
  }
  if (admin) {
    merged["x-appwrite-mode"] = "admin";
  }
  let payload = body;
  if (body !== undefined && typeof body !== "string" && !(body instanceof Uint8Array)) {
    payload = JSON.stringify(body);
    merged["content-type"] = "application/json";
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, {
    method,
    headers: merged,
    body: payload,
    redirect: "manual",
  });
  const text = await response.text();
  return { status: response.status, body: parse && text ? JSON.parse(text) : text, headers: response.headers };
};
const webhook = async (provider, event, body, headers = {}) => {
  const payload = typeof body === "string" ? body : JSON.stringify(body);
  const response = await runtime.dispatchFetch(`http://127.0.0.1/v1/vcs/${provider}/events`, {
    method: "POST",
    headers: event ? { "x-github-event": event, ...headers } : headers,
    body: payload,
    redirect: "manual",
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
};
const countJobs = async (project, kind = "") => {
  const row = await db
    .prepare(
      "SELECT count(*) AS total FROM platform_vcs_jobs WHERE project_id=?1" +
        (kind ? " AND kind=?2" : ""),
    )
    .bind(...(kind ? [project, kind] : [project]))
    .first();
  return row.total;
};

try {
  db = await runtime.getD1Database("PLATFORM");
  await migrate(db);
  await seed(db);

  // --- Installations -----------------------------------------------------
  const listA = await request("/vcs/installations");
  assert.equal(listA.status, 200);
  assert.equal(listA.body.total, 4);
  assert.deepEqual(
    listA.body.installations.map((installation) => installation.$id).sort(),
    ["install-a", "install-bitbucket", "install-gitea", "install-gitlab"],
  );
  const listB = await request("/vcs/installations", { project: projectB, key: keyB });
  assert.equal(listB.status, 200);
  assert.equal(listB.body.total, 2);
  assert.ok(listB.body.installations.every((installation) => installation.provider !== "github" || installation.$id === "install-b"));
  passed("installations_are_project_scoped");

  const crossGet = await request("/vcs/installations/install-b", { project: projectA });
  assert.equal(crossGet.status, 404);
  assert.equal(crossGet.body.type, "installation_not_found");
  const crossDelete = await request("/vcs/installations/install-b", { method: "DELETE", project: projectA });
  assert.equal(crossDelete.status, 404);
  assert.equal((await request("/vcs/installations/install-b", { project: projectB, key: keyB })).status, 200);
  passed("cross_project_installation_denied");

  // A console session proves who the caller is, not that they belong to the
  // target project. Every project-scoped VCS route must deny a foreign console
  // account before reading installations or minting provider tokens.
  const foreignCaller = { project: projectA, key: null, session: foreignSession, admin: true };
  const foreignRoutes = [
    ["GET", "/vcs/installations"],
    ["GET", "/vcs/jobs"],
    ["GET", "/vcs/jobs/missing"],
    ["GET", "/vcs/installations/install-a"],
    ["DELETE", "/vcs/installations/install-a"],
    ["GET", "/vcs/installations/install-a/namespaces"],
    ["GET", "/vcs/github/installations/install-a/providerRepositories?type=runtime"],
    ["GET", "/vcs/github/installations/install-a/providerRepositories/555"],
    ["GET", "/vcs/github/installations/install-a/providerRepositories/555/branches"],
    ["GET", "/vcs/github/installations/install-a/providerRepositories/555/contents"],
    ["POST", "/vcs/github/installations/install-a/providerRepositories", { name: "foreign", private: false }],
    ["POST", "/vcs/github/installations/install-a/detections", { providerRepositoryId: "555", type: "runtime" }],
    ["PATCH", "/vcs/github/installations/install-a/repositories/link-a", { providerPullRequestId: "9" }],
    ["GET", "/vcs/github/authorize"],
  ];
  for (const [method, route, body] of foreignRoutes) {
    const denied = await request(route, { ...foreignCaller, method, body });
    assert.ok([401, 404].includes(denied.status), `${method} ${route} denied with ${denied.status}`);
    assert.ok(
      ["project_not_found", "general_unauthorized_scope", "user_unauthorized"].includes(denied.body.type),
      `${method} ${route} denial shape`,
    );
    for (const field of ["installations", "runtimeProviderRepositories", "branches", "contents", "id", "framework", "runtime", "providerInstallationId"]) {
      assert.equal(denied.body[field], undefined, `${method} ${route} leaks ${field}`);
    }
  }
  assert.equal((await request("/vcs/installations/install-a")).status, 200, "foreign DELETE changed nothing");
  const ownerList = await request("/vcs/installations", { key: null, session: ownerSession, admin: true });
  assert.equal(ownerList.status, 200);
  assert.equal(ownerList.body.total, 4);
  const foreignOwnerList = await request("/vcs/installations", {
    project: projectB,
    key: null,
    session: foreignSession,
    admin: true,
  });
  assert.equal(foreignOwnerList.status, 200);
  const limitedList = await request("/vcs/installations", { key: null, session: limitedSession });
  assert.equal(limitedList.status, 401);
  assert.equal(limitedList.body.type, "general_unauthorized_scope");
  assert.equal(limitedList.body.installations, undefined);
  passed("vcs_project_membership_and_permissions_required");

  const filtered = await request(
    "/vcs/installations?queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "equal", attribute: "provider", values: ["gitlab"] })),
  );
  assert.equal(filtered.status, 200);
  assert.deepEqual(filtered.body.installations.map((installation) => installation.$id), ["install-gitlab"]);
  const badQuery = await request(
    "/vcs/installations?queries%5B%5D=" + encodeURIComponent(JSON.stringify({ method: "greaterThan", attribute: "provider", values: ["x"] })),
  );
  assert.equal(badQuery.status, 400);
  assert.equal(badQuery.body.type, "general_query_invalid");
  passed("installation_filters_and_query_validation");

  const namespaces = await request("/vcs/installations/install-a/namespaces");
  assert.equal(namespaces.status, 200);
  assert.deepEqual(namespaces.body.namespaces[0], {
    $id: "42",
    name: "acme",
    path: "acme",
    type: "organization",
    avatarUrl: "",
  });
  passed("namespaces_follow_the_installation_owner");

  // --- Provider repositories against the stub provider --------------------
  const repositories = await request(
    "/vcs/github/installations/install-a/providerRepositories?type=runtime&total=true",
  );
  assert.equal(repositories.status, 200);
  assert.equal(repositories.body.type, "runtime");
  assert.equal(repositories.body.total, 1);
  const runtimeRepo = repositories.body.runtimeProviderRepositories[0];
  assert.equal(runtimeRepo.id, "555");
  assert.equal(runtimeRepo.name, "widgets");
  assert.equal(runtimeRepo.provider, "github");
  assert.equal(runtimeRepo.runtime, "node-26");
  assert.deepEqual(runtimeRepo.variables, [{ name: "PORT", value: "3000" }, { name: "API_URL", value: "https://example.test" }]);
  passed("provider_repositories_list_and_runtime_detection");

  const frameworkRepositories = await request(
    "/vcs/github/installations/install-a/providerRepositories?type=framework&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [4] })),
  );
  assert.equal(frameworkRepositories.status, 200);
  assert.equal(frameworkRepositories.body.frameworkProviderRepositories[0].framework, "nextjs");
  const invalidType = await request("/vcs/github/installations/install-a/providerRepositories");
  assert.equal(invalidType.status, 400);
  assert.equal(invalidType.body.type, "general_argument_invalid");
  passed("provider_repositories_framework_detection");

  const repository = await request("/vcs/github/installations/install-a/providerRepositories/555");
  assert.equal(repository.status, 200);
  assert.equal(repository.body.id, "555");
  assert.equal(repository.body.defaultBranch, "main");
  assert.equal(repository.body.authorized, true);
  const missingRepository = await request("/vcs/github/installations/install-a/providerRepositories/999");
  assert.equal(missingRepository.status, 404);
  assert.equal(missingRepository.body.type, "provider_repository_not_found");
  passed("provider_repository_get");

  const branches = await request("/vcs/github/installations/install-a/providerRepositories/555/branches");
  assert.equal(branches.status, 200);
  assert.deepEqual(branches.body.branches.map((branch) => branch.name), ["main", "release/1.0"]);
  const contents = await request("/vcs/github/installations/install-a/providerRepositories/555/contents");
  assert.equal(contents.status, 200);
  assert.deepEqual(
    contents.body.contents.map((entry) => [entry.name, entry.isDirectory]),
    [["package.json", false], [".env.example", false], ["next.config.js", false], ["src", true]],
  );
  passed("provider_repository_branches_and_contents");

  const detection = await request("/vcs/github/installations/install-a/detections", {
    method: "POST",
    body: { providerRepositoryId: "555", type: "framework" },
  });
  assert.equal(detection.status, 200);
  assert.equal(detection.body.framework, "nextjs");
  assert.equal(detection.body.buildCommand, "npm run build");
  const detectionRow = await db
    .prepare(
      "SELECT response FROM platform_vcs_detections WHERE project_id=?1 AND installation_id=?2 AND provider_repository_id=?3 AND type='framework'",
    )
    .bind(projectA, "install-a", "555")
    .first();
  assert.ok(detectionRow, "detection is durable");
  assert.equal(JSON.parse(detectionRow.response).framework, "nextjs");
  passed("detection_is_persisted");

  const created = await request("/vcs/github/installations/install-a/providerRepositories", {
    method: "POST",
    body: { name: "created-by-proof", private: true },
  });
  assert.equal(created.status, 200);
  assert.equal(created.body.name, "created-by-proof");
  passed("provider_repository_create");

  // --- updateExternalDeployments -----------------------------------------
  const missingPull = await request("/vcs/github/installations/install-a/repositories/link-a", {
    method: "PATCH",
    body: {},
  });
  assert.equal(missingPull.status, 400);
  assert.equal(missingPull.body.type, "general_argument_invalid");
  const readOnlyPull = await request("/vcs/github/installations/install-a/repositories/link-a", {
    method: "PATCH",
    key: keyReadOnly,
    body: { providerPullRequestId: "7" },
  });
  assert.equal(readOnlyPull.status, 401);
  assert.equal(readOnlyPull.body.type, "general_unauthorized_scope");
  const external = await request("/vcs/github/installations/install-a/repositories/link-a", {
    method: "PATCH",
    body: { providerPullRequestId: "7" },
  });
  assert.equal(external.status, 204);
  const link = await db
    .prepare("SELECT provider_pull_request_ids FROM platform_vcs_repositories WHERE project_id=?1 AND id='link-a'")
    .bind(projectA)
    .first();
  assert.deepEqual(JSON.parse(link.provider_pull_request_ids), ["7"]);
  const externalJob = await db
    .prepare(
      "SELECT payload FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND event='external_deployment'",
    )
    .bind(projectA)
    .first();
  assert.ok(externalJob, "external deployment persists a build job");
  assert.equal(JSON.parse(externalJob.payload).branch, "feature/proof");
  assert.deepEqual(JSON.parse(externalJob.payload).affectedFiles, ["src/index.js", "old.js", "renamed.js"]);
  const duplicate = await request("/vcs/github/installations/install-a/repositories/link-a", {
    method: "PATCH",
    body: { providerPullRequestId: "7" },
  });
  assert.equal(duplicate.status, 409);
  assert.equal(duplicate.body.type, "provider_contribution_conflict");
  const missingLink = await request("/vcs/github/installations/install-a/repositories/missing", {
    method: "PATCH",
    body: { providerPullRequestId: "7" },
  });
  assert.equal(missingLink.status, 404);
  assert.equal(missingLink.body.type, "repository_not_found");
  const crossLink = await request("/vcs/github/installations/install-b/repositories/link-a", {
    method: "PATCH",
    project: projectB,
    key: keyB,
    body: { providerPullRequestId: "7" },
  });
  assert.equal(crossLink.status, 404);
  passed("external_deployment_validation_and_job");

  // --- Webhooks ----------------------------------------------------------
  const push = (repositoryId, installationId, branch = "main", owner = "acme") =>
    JSON.stringify({
      ref: `refs/heads/${branch}`,
      after: "abcdef123456",
      created: false,
      deleted: false,
      repository: {
        id: repositoryId,
        name: "widgets",
        full_name: `${owner}/widgets`,
        owner: { login: owner, name: owner },
        html_url: `https://github.com/${owner}/widgets`,
      },
      installation: { id: installationId },
      head_commit: {
        id: "abcdef123456",
        author: { name: "Proof Author", email: "proof@example.test" },
        message: "Proof push",
        url: "https://github.com/acme/widgets/commit/abcdef123456",
      },
      commits: [{ added: ["src/index.js"], modified: ["package.json"], removed: [] }],
      sender: { html_url: "https://github.com/proof" },
    });

  const jobsBefore = await countJobs(projectA);
  const invalid = await webhook("github", "push", push(555, 42), {
    "x-hub-signature-256": "sha256=" + "0".repeat(64),
    "x-github-delivery": "delivery-invalid",
  });
  assert.equal(invalid.status, 401);
  assert.equal(invalid.body.type, "general_access_forbidden");
  assert.equal(await countJobs(projectA), jobsBefore, "invalid signature writes nothing");
  passed("github_invalid_signature_rejected_before_d1");

  const body = push(555, 42);
  const valid = await webhook("github", "push", body, {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(body).digest("hex"),
    "x-github-delivery": "delivery-valid",
  });
  assert.equal(valid.status, 200);
  assert.equal(valid.body.events.length, 1);
  assert.equal(valid.body.events[0].branch, "main");
  assert.equal(await countJobs(projectA, "webhook"), 1);
  const build = await db
    .prepare(
      "SELECT payload FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND event='push' AND resource_id='fn-a'",
    )
    .bind(projectA)
    .first();
  assert.ok(build, "a valid push persists a build job for the linked function");
  assert.equal(JSON.parse(build.payload).commitHash, "abcdef123456");
  assert.deepEqual(JSON.parse(build.payload).affectedFiles, ["package.json", "src/index.js"]);
  passed("github_valid_push_fans_out_to_jobs");

  // Same delivery again is deduplicated.
  const replay = await webhook("github", "push", body, {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(body).digest("hex"),
    "x-github-delivery": "delivery-valid",
  });
  assert.equal(replay.status, 200);
  assert.equal(await countJobs(projectA, "webhook"), 1);
  const processedWebhook = await db
    .prepare(
      "SELECT id,status,attempts FROM platform_vcs_jobs WHERE project_id=?1 AND kind='webhook' AND delivery_id='delivery-valid:main'",
    )
    .bind(projectA)
    .first();
  assert.equal(processedWebhook.status, "done");
  assert.equal(processedWebhook.attempts, 1);
  const queuedBuild = await db
    .prepare(
      "SELECT status,attempts,last_error FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND event='push' AND resource_id='fn-a'",
    )
    .bind(projectA)
    .first();
  assert.equal(queuedBuild.status, "pending", "the build waits for the deployment it just created");
  assert.equal(queuedBuild.attempts, 1);
  assert.match(queuedBuild.last_error, /Deployment .* was created/);
  const jobs = await request("/vcs/jobs");
  assert.equal(jobs.status, 200);
  assert.ok(jobs.body.total >= 2);
  assert.ok(jobs.body.jobs.every((job) => typeof job.status === "string"));
  const jobStatus = await request(`/vcs/jobs/${processedWebhook.id}?refresh=1`);
  assert.equal(jobStatus.status, 200);
  assert.equal(jobStatus.body.status, "done");
  const foreignJob = await request(`/vcs/jobs/${processedWebhook.id}`, { project: projectB, key: keyB });
  assert.equal(foreignJob.status, 404);
  assert.equal(foreignJob.body.type, "job_not_found");
  passed("webhook_delivery_is_deduplicated");

  // Terminal jobs and abandoned OAuth state age out; the same bounded pass
  // prunes them while the delivery it was triggered by is processed.
  const oldFinished = Date.now() - 8 * 86_400_000;
  await db
    .prepare(
      "INSERT INTO platform_vcs_jobs(project_id,id,provider,kind,event,payload,status,attempts,available_at_ms," +
        "lease,lease_until_ms,last_error,created_at_ms,finished_at_ms,created_at,updated_at) " +
        "VALUES(?1,?2,'github','webhook','push',?, 'done',1,0,'',0,'',?,?,?,?)",
    )
    .bind(projectA, "old-vcs-job", JSON.stringify({ email: "contributor@example.test" }), oldFinished, oldFinished, stamp, stamp)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_vcs_pkce(project_id,nonce,provider,verifier,created_at,expires_at_ms) VALUES(?1,?2,'github','old',?3,?)",
    )
    .bind(projectA, "old-pkce", stamp, Date.now() - 60_000)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_vcs_state_locks(project_id,lock_key,claim,created_at,expires_at_ms) VALUES(?1,'old-lock','old-claim',?,?)",
    )
    .bind(projectA, stamp, Date.now() - 60_000)
    .run();
  const retentionBody = push(555, 42, "retention");
  const retentionPush = await webhook("github", "push", retentionBody, {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(retentionBody).digest("hex"),
    "x-github-delivery": "delivery-retention",
  });
  assert.equal(retentionPush.status, 200);
  for (const [table, where] of [
    ["platform_vcs_jobs", "id='old-vcs-job'"],
    ["platform_vcs_pkce", "nonce='old-pkce'"],
    ["platform_vcs_state_locks", "lock_key='old-lock'"],
  ]) {
    const row = await db.prepare(`SELECT count(*) AS total FROM ${table} WHERE project_id=?1 AND ${where}`).bind(projectA).first();
    assert.equal(row.total, 0, `${table} prunes expired rows`);
  }
  passed("job_and_oauth_retention");

  // A delivery header is optional; the signed body digest is the fallback key,
  // so a redelivery without one still does not duplicate the jobs.
  const noDelivery = push(555, 42, "no-delivery-header");
  const noDeliveryHeaders = {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(noDelivery).digest("hex"),
  };
  const firstNoDelivery = await webhook("github", "push", noDelivery, noDeliveryHeaders);
  assert.equal(firstNoDelivery.status, 200);
  const webhookJobs = await countJobs(projectA, "webhook");
  const secondNoDelivery = await webhook("github", "push", noDelivery, noDeliveryHeaders);
  assert.equal(secondNoDelivery.status, 200);
  assert.equal(await countJobs(projectA, "webhook"), webhookJobs, "empty delivery header still deduplicates");
  const fallback = await db
    .prepare(
      "SELECT delivery_id FROM platform_vcs_jobs WHERE project_id=?1 AND kind='webhook' ORDER BY rowid DESC LIMIT 1",
    )
    .bind(projectA)
    .first();
  assert.match(fallback.delivery_id, /^sha256:[0-9a-f]{64}:push:no-delivery-header$/);
  passed("empty_delivery_id_uses_body_digest");

  // GitLab: the token is compared as a plain shared secret.
  const gitlabBody = JSON.stringify({
    ref: "refs/heads/main",
    before: "0".repeat(40),
    after: "abcdef123456",
    checkout_sha: "abcdef123456",
    project: { id: 1001, name: "gitlab-project", namespace: "acme", web_url: "https://gitlab.example/acme/project" },
    commits: [{ id: "abcdef123456", added: ["src/a.js"], modified: [], removed: [], author: { name: "Proof", email: "proof@example.test" }, message: "Proof" }],
  });
  const gitlabInvalid = await webhook("gitlab", "Push Hook", gitlabBody, {
    "x-gitlab-event": "Push Hook",
    "x-gitlab-token": "wrong",
  });
  assert.equal(gitlabInvalid.status, 401);
  const gitlabValid = await webhook("gitlab", "Push Hook", gitlabBody, {
    "x-gitlab-event": "Push Hook",
    "x-gitlab-token": gitlabSecret,
    "x-gitlab-event-uuid": "gitlab-delivery-1",
  });
  assert.equal(gitlabValid.status, 200);
  assert.equal(gitlabValid.body.events.length, 1);
  assert.ok(
    await db
      .prepare("SELECT 1 AS present FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND resource_id='fn-gl'")
      .bind(projectA)
      .first(),
    "GitLab push persists a build job",
  );
  passed("gitlab_token_signature");

  // Gitea: unprefixed HMAC-SHA256.
  const giteaBody = push(1002, 0, "main", "acme");
  const giteaInvalid = await webhook("gitea", "push", giteaBody, {
    "x-gitea-event": "push",
    "x-gitea-signature": "0".repeat(64),
  });
  assert.equal(giteaInvalid.status, 401);
  const giteaValid = await webhook("gitea", "push", giteaBody, {
    "x-gitea-event": "push",
    "x-gitea-signature": createHmac("sha256", giteaSecret).update(giteaBody).digest("hex"),
    "x-gitea-delivery": "gitea-delivery-1",
  });
  assert.equal(giteaValid.status, 200);
  assert.ok(
    await db
      .prepare("SELECT 1 AS present FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND resource_id='site-gt'")
      .bind(projectA)
      .first(),
    "Gitea push persists a build job for the linked site",
  );
  passed("gitea_hmac_signature");

  // Bitbucket: prefixed HMAC-SHA256 over the raw body.
  const bitbucketBody = JSON.stringify({
    repository: { full_name: "acme/repo-bb", name: "repo-bb", links: { html: { href: "https://bitbucket.org/acme/repo-bb" } } },
    push: { changes: [{ created: false, closed: false, new: { type: "branch", name: "main", target: { hash: "abc", message: "Proof", links: { html: { href: "https://bitbucket.org/acme/repo-bb/commits/abc" } } } } }] },
  });
  const bitbucketInvalid = await webhook("bitbucket", "repo:push", bitbucketBody, {
    "x-event-key": "repo:push",
    "x-hub-signature": "sha256=" + "0".repeat(64),
  });
  assert.equal(bitbucketInvalid.status, 401);
  const bitbucketValid = await webhook("bitbucket", "repo:push", bitbucketBody, {
    "x-event-key": "repo:push",
    "x-hub-signature": "sha256=" + createHmac("sha256", bitbucketSecret).update(bitbucketBody).digest("hex"),
    "x-request-uuid": "bitbucket-delivery-1",
  });
  assert.equal(bitbucketValid.status, 200);
  assert.ok(
    await db
      .prepare("SELECT 1 AS present FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND resource_id='fn-bb'")
      .bind(projectA)
      .first(),
    "Bitbucket push persists a build job",
  );
  passed("bitbucket_hmac_signature");

  // Cross-project isolation: a push for project B's installation must not
  // create work in project A.
  const beforeA = await countJobs(projectA);
  const bBody = push(777, 99, "main", "beta");
  const bPush = await webhook("github", "push", bBody, {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(bBody).digest("hex"),
    "x-github-delivery": "delivery-b",
  });
  assert.equal(bPush.status, 200);
  assert.equal(await countJobs(projectA), beforeA, "project A sees no project B work");
  assert.ok(
    await db
      .prepare("SELECT 1 AS present FROM platform_vcs_jobs WHERE project_id=?1 AND kind='build' AND resource_id='fn-b'")
      .bind(projectB)
      .first(),
    "project B gets the build job",
  );
  passed("webhook_cross_project_isolation");

  // Installation deletion reaches every project holding the installation.
  const deletion = JSON.stringify({ action: "deleted", installation: { id: 42 } });
  const deleted = await webhook("github", "installation", deletion, {
    "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(deletion).digest("hex"),
    "x-github-delivery": "delivery-delete",
  });
  assert.equal(deleted.status, 200);
  assert.equal((await request("/vcs/installations/install-a")).status, 404);
  assert.equal((await request("/vcs/installations/install-b", { project: projectB, key: keyB })).status, 200);
  passed("installation_deletion_event");

  // The deletion event removed install-a and cascaded its repository links.
  // The consumer scenarios below push to that repository again, so restore the
  // installation and link they exercise.
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization," +
          "personal,access_token,refresh_token,access_token_expiry_ms,review_new_repositories,created_at,updated_at) " +
          "VALUES(?,?,?,?,?,?, '', '', NULL, 0, ?, ?)",
      )
      .bind(projectA, "install-a", "github", "42", "acme", 0, stamp, stamp),
    db
      .prepare(
        "INSERT INTO platform_vcs_repositories(project_id,id,installation_id,provider_repository_id," +
          "resource_type,resource_id,provider_pull_request_ids,strength,created_at,updated_at) " +
          "VALUES(?,?,?,?,?,?, '[]', 'normal', ?, ?)",
      )
      .bind(projectA, "link-a", "install-a", "555", "function", "fn-a", stamp, stamp),
  ]);

  // --- Remaining CRUD ----------------------------------------------------
  assert.equal((await request("/vcs/installations/install-b", { project: projectB, key: keyB, method: "DELETE" })).status, 204);
  assert.equal((await request("/vcs/installations/install-b", { project: projectB, key: keyB })).status, 404);
  passed("installation_delete");

  // --- Authorize surface -------------------------------------------------
  const consoleCaller = { key: null, session: ownerSession, admin: true };
  const keyAuthorize = await request("/vcs/github/authorize");
  assert.equal(keyAuthorize.status, 401);
  const authorize = await request(
    "/vcs/github/authorize?success=http%3A%2F%2F127.0.0.1%2Fok",
    { ...consoleCaller, parse: false },
  );
  assert.equal(authorize.status, 301);
  const githubLocation = authorize.headers.get("location");
  assert.ok(githubLocation.startsWith("https://github.com/apps/appwrite/installations/new?"));
  assert.ok(githubLocation.includes("state="));
  assert.ok(!githubLocation.includes("code_challenge="));
  const openRedirect = await request(
    "/vcs/github/authorize?success=https%3A%2F%2Fevil.example%2Fphish",
    consoleCaller,
  );
  assert.equal(openRedirect.status, 400);
  assert.equal(openRedirect.body.type, "general_argument_invalid");
  const gitlabAuthorize = await request("/vcs/gitlab/authorize", { ...consoleCaller, parse: false });
  assert.equal(gitlabAuthorize.status, 301);
  const gitlabLocation = new URL(gitlabAuthorize.headers.get("location"));
  assert.ok(gitlabLocation.origin === "https://gitlab.example");
  assert.equal(gitlabLocation.searchParams.get("code_challenge_method"), "S256");
  assert.ok((gitlabLocation.searchParams.get("code_challenge") || "").length >= 43);
  assert.equal(gitlabLocation.searchParams.get("scope"), "read_user api", "GitLab requests the documented scopes");
  const gitlabState = gitlabLocation.searchParams.get("state");
  gitlabChallenge = gitlabLocation.searchParams.get("code_challenge");
  const foreignCallback = await request(
    "/vcs/gitlab/callback?code=gl-code&state=" + encodeURIComponent(gitlabState),
    { key: null, session: foreignSession, admin: true, parse: false },
  );
  assert.equal(foreignCallback.status, 301, "a callback from another console account is refused");
  assert.match(foreignCallback.headers.get("location") || "", /error=/, "the refusal is a failure redirect");
  assert.equal(
    (
      await db
        .prepare(
          "SELECT count(*) AS total FROM platform_vcs_installations WHERE project_id=?1 AND provider='gitlab' AND provider_installation_id='gl-user-1'",
        )
        .bind(projectA)
        .first()
    ).total,
    0,
    "a foreign callback writes no installation",
  );
  const gitlabCallback = await request(
    "/vcs/gitlab/callback?code=gl-code&state=" + encodeURIComponent(gitlabState),
    { ...consoleCaller, parse: false },
  );
  assert.equal(gitlabCallback.status, 301);
  assert.equal(gitlabPkceValid, true, "the token exchange redeems the stored PKCE verifier");
  const gitlabReplay = await request(
    "/vcs/gitlab/callback?code=gl-code&state=" + encodeURIComponent(gitlabState),
    { ...consoleCaller, parse: false },
  );
  assert.equal(gitlabReplay.status, 301, "a replayed state is refused");
  assert.match(gitlabReplay.headers.get("location") || "", /error=/, "the replay is a failure redirect");
  const gitlabInstallation = await db
    .prepare(
      "SELECT id,access_token,refresh_token,access_token_expiry_ms FROM platform_vcs_installations WHERE project_id=?1 AND provider='gitlab' AND provider_installation_id='gl-user-1'",
    )
    .bind(projectA)
    .first();
  assert.ok(gitlabInstallation, "the GitLab callback stores a personal installation");
  assert.equal(
    (
      await db
        .prepare(
          "SELECT count(*) AS total FROM platform_vcs_installations WHERE project_id=?1 AND provider='gitlab' AND provider_installation_id='gl-user-1'",
        )
        .bind(projectA)
        .first()
    ).total,
    1,
    "the state is worth exactly one installation",
  );
  assert.notEqual(gitlabInstallation.access_token, "gloas_proof", "the provider token is sealed at rest");
  assert.ok(JSON.parse(gitlabInstallation.access_token).version, "the sealed token records its key version");
  const gitlabRepositories = await request(
    `/vcs/gitlab/installations/${gitlabInstallation.id}/providerRepositories?type=runtime&queries%5B%5D=` +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [2] })),
  );
  assert.equal(gitlabRepositories.status, 200);
  assert.equal(gitlabRepositories.body.total, 3, "the total counts every matching namespace project");
  assert.deepEqual(
    gitlabRepositories.body.runtimeProviderRepositories.map((repo) => repo.name),
    ["gl-one", "gl-two"],
    "namespace filtering happens before the page cut",
  );
  assert.ok(gitlabRepositories.body.runtimeProviderRepositories.every((repo) => repo.runtime === "ruby-4.0"));
  passed("gitlab_repository_pagination_filters_before_slicing");

  const crossProviderState = new URL(githubLocation).searchParams.get("state");
  const crossProvider = await request(
    "/vcs/gitlab/callback?code=proof&state=" + encodeURIComponent(crossProviderState),
  );
  assert.equal(crossProvider.status, 400);
  assert.equal(crossProvider.body.type, "general_argument_invalid");
  const unconfigured = await request("/vcs/origin/authorize", consoleCaller);
  assert.equal(unconfigured.status, 500);
  assert.equal(unconfigured.body.type, "general_server_error");
  assert.match(unconfigured.body.message, /not implemented|not configured/);
  const callback = await request("/vcs/github/callback");
  assert.equal(callback.status, 400);
  assert.equal(callback.body.type, "general_argument_invalid");
  passed("authorize_state_pkce_and_redirect_hardening");

  // --- Bitbucket PKCE status and provider scopes -------------------------
  // Bitbucket Cloud OAuth 2.0 has no PKCE parameter, so the authorize URL must
  // not advertise one; the signed state and one-time lock bind the callback.
  const bitbucketAuthorize = await request("/vcs/bitbucket/authorize", { ...consoleCaller, parse: false });
  assert.equal(bitbucketAuthorize.status, 301);
  const bitbucketLocation = new URL(bitbucketAuthorize.headers.get("location"));
  assert.equal(bitbucketLocation.origin, "https://bitbucket.org");
  assert.equal(bitbucketLocation.pathname, "/site/oauth2/authorize");
  assert.equal(
    bitbucketLocation.searchParams.get("scope"),
    "account repository:write pullrequest:write webhook",
    "Bitbucket requests the documented scopes",
  );
  assert.equal(bitbucketLocation.searchParams.get("code_challenge"), null, "Bitbucket has no PKCE challenge");
  assert.equal(
    bitbucketLocation.searchParams.get("code_challenge_method"),
    null,
    "Bitbucket has no PKCE method",
  );
  const bitbucketState = bitbucketLocation.searchParams.get("state");
  const bitbucketCallback = await request(
    "/vcs/bitbucket/callback?code=bb-code&state=" + encodeURIComponent(bitbucketState),
    { ...consoleCaller, parse: false },
  );
  assert.equal(bitbucketCallback.status, 301);
  const bitbucketInstallation = await db
    .prepare(
      "SELECT id,access_token,provider_installation_id FROM platform_vcs_installations WHERE project_id=?1 AND provider='bitbucket' AND provider_installation_id='{proof-bitbucket-user}'",
    )
    .bind(projectA)
    .first();
  assert.ok(bitbucketInstallation, "the Bitbucket callback stores a personal installation");
  assert.notEqual(bitbucketInstallation.access_token, "bboas_proof", "the Bitbucket token is sealed at rest");
  const bitbucketReplay = await request(
    "/vcs/bitbucket/callback?code=bb-code&state=" + encodeURIComponent(bitbucketState),
    { ...consoleCaller, parse: false },
  );
  assert.equal(bitbucketReplay.status, 301, "the Bitbucket state is single-use");
  assert.match(bitbucketReplay.headers.get("location") || "", /error=/);
  passed("bitbucket_pkce_exclusion_and_scoped_authorize");

  const giteaAuthorize = await request("/vcs/gitea/authorize", { ...consoleCaller, parse: false });
  assert.equal(giteaAuthorize.status, 301);
  const giteaLocation = new URL(giteaAuthorize.headers.get("location"));
  assert.equal(giteaLocation.origin, "https://gitea.example");
  assert.equal(
    giteaLocation.searchParams.get("scope"),
    "read:repository write:repository read:organization read:issue write:issue",
    "Gitea requests the documented scopes",
  );
  assert.equal(giteaLocation.searchParams.get("code_challenge_method"), "S256");
  const giteaState = giteaLocation.searchParams.get("state");
  const giteaCallback = await request(
    "/vcs/gitea/callback?code=gt-code&state=" + encodeURIComponent(giteaState),
    { ...consoleCaller, parse: false },
  );
  assert.equal(giteaCallback.status, 301);
  const giteaInstallation = await db
    .prepare(
      "SELECT id,access_token FROM platform_vcs_installations WHERE project_id=?1 AND provider='gitea' AND provider_installation_id='7'",
    )
    .bind(projectA)
    .first();
  assert.ok(giteaInstallation, "the Gitea callback stores a personal installation");
  assert.notEqual(giteaInstallation.access_token, "gtoas_proof", "the Gitea token is sealed at rest");

  // --- VCS jobs create deployments and apply their outcome ---------------
  const jobFor = async (delivery, resource) =>
    db
      .prepare(
        "SELECT id,status,attempts,last_error FROM platform_vcs_jobs" +
          " WHERE project_id=?1 AND kind='build' AND delivery_id LIKE ?2 AND resource_id=?3",
      )
      .bind(projectA, delivery + "%", resource)
      .first();
  const deploymentFor = async (resource, branch = "") =>
    db
      .prepare(
        "SELECT id,status,document FROM platform_compute_deployments" +
          " WHERE project_id=?1 AND resource_id=?2 AND (?3='' OR provider_branch=?3)" +
          " ORDER BY created_at_ms DESC, id DESC LIMIT 1",
      )
      .bind(projectA, resource, branch)
      .first();
  const readyJob = async (job) => {
    await db.prepare("UPDATE platform_vcs_jobs SET available_at_ms=0 WHERE project_id=?1 AND id=?2").bind(projectA, job.id).run();
    return job.id;
  };
  const signedPush = (body, delivery) =>
    webhook("github", "push", body, {
      "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(body).digest("hex"),
      "x-github-delivery": delivery,
    });
  const noopDelivery = async () => {
    const body = JSON.stringify({ action: "created", installation: { id: 42 } });
    return webhook("github", "installation", body, {
      "x-hub-signature-256": "sha256=" + createHmac("sha256", githubSecret).update(body).digest("hex"),
      "x-github-delivery": "noop-" + Math.random().toString(16).slice(2),
    });
  };

  const githubBuildBody = push(555, 42);
  const githubBuildPush = await signedPush(githubBuildBody, "gh-build-1");
  assert.equal(githubBuildPush.status, 200);
  const githubBuildJob = await jobFor("gh-build-1", "fn-a");
  assert.ok(githubBuildJob, "the push created a build job");
  assert.equal(githubBuildJob.status, "pending", "the consumer requeues while the build is pending");
  assert.equal(githubBuildJob.attempts, 1);
  assert.match(githubBuildJob.last_error, /Deployment .* was created/);
  const githubDeployment = await deploymentFor("fn-a", "main");
  assert.ok(githubDeployment, "the consumer created a deployment");
  const githubDeploymentDocument = JSON.parse(githubDeployment.document);
  assert.equal(githubDeployment.status, "waiting");
  assert.equal(githubDeploymentDocument.type, "vcs");
  assert.equal(githubDeploymentDocument.providerCommitHash, "abcdef123456");
  assert.equal(githubDeploymentDocument.providerBranch, "main");
  assert.equal(githubDeploymentDocument.providerRepositoryOwner, "acme");
  assert.equal(githubArchiveAuthorization, "Bearer ghs_synthetic", "the minted GitHub App token authenticates the archive");
  const githubUpload = await db
    .prepare("SELECT source_size,parts,received FROM platform_compute_uploads WHERE project_id=?1 AND deployment_id=?2")
    .bind(projectA, githubDeployment.id)
    .first();
  assert.ok(githubUpload, "the deployment has source parts");
  assert.equal(githubUpload.received, githubUpload.parts, "every source part is recorded");
  assert.ok(
    await db
      .prepare("SELECT 1 AS present FROM platform_compute_build_intents WHERE project_id=?1 AND deployment_id=?2")
      .bind(projectA, githubDeployment.id)
      .first(),
    "the build intent is queued",
  );
  const bucket = await runtime.getR2Bucket("FILES");
  const part = await db
    .prepare("SELECT object_key FROM platform_compute_upload_parts WHERE project_id=?1 AND deployment_id=?2 LIMIT 1")
    .bind(projectA, githubDeployment.id)
    .first();
  assert.ok(await bucket.get(part.object_key), "the source object is in FILES");
  const outbox = await db
    .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id=?1 AND event=?2")
    .bind(projectA, `functions.fn-a.deployments.${githubDeployment.id}.create`)
    .first();
  assert.equal(outbox.total, 1, "the deployment creation is audited once");
  await db
    .prepare("UPDATE platform_compute_deployments SET status='ready' WHERE project_id=?1 AND id=?2")
    .bind(projectA, githubDeployment.id)
    .run();
  await readyJob(githubBuildJob);
  const githubStatus = await request(`/vcs/jobs/${githubBuildJob.id}?refresh=1`);
  assert.equal(githubStatus.status, 200);
  assert.equal(githubStatus.body.status, "done", "the consumer applies the ready build outcome");
  assert.equal(githubStatus.body.deploymentStatus, "ready");
  assert.equal(githubStatus.body.payload, undefined, "job status does not expose the stored provider payload");
  const replayBuild = await signedPush(githubBuildBody, "gh-build-1");
  assert.equal(replayBuild.status, 200);
  assert.equal(
    (await db.prepare("SELECT count(*) AS total FROM platform_vcs_jobs WHERE project_id=?1 AND delivery_id LIKE 'gh-build-1%'").bind(projectA).first()).total,
    2,
    "a replayed delivery adds no second webhook/build pair",
  );
  passed("vcs_job_creates_deployment_and_applies_outcome");

  await insertResource(projectA, "function", "fn-gl-consumer", {
    name: "fn-gl-consumer",
    runtime: "node-22",
    entrypoint: "src/index.js",
    installationId: gitlabInstallation.id,
    providerRepositoryId: "1001",
    providerRepositoryName: "gitlab-project",
    providerRepositoryOwner: "acme",
    providerBranch: "main",
  });
  await insertLink(projectA, "link-gl-consumer", gitlabInstallation.id, "1001", "function", "fn-gl-consumer");
  const gitlabBuildBody = JSON.stringify({
    ref: "refs/heads/main",
    before: "0".repeat(40),
    after: "abcdef123456",
    checkout_sha: "abcdef123456",
    project: { id: 1001, name: "gitlab-project", namespace: "acme", web_url: "https://gitlab.example/acme/project" },
    commits: [
      {
        id: "abcdef123456",
        added: ["src/a.js"],
        modified: [],
        removed: [],
        author: { name: "Proof", email: "proof@example.test" },
        message: "Proof",
      },
    ],
  });
  const gitlabBuild = await webhook("gitlab", "Push Hook", gitlabBuildBody, {
    "x-gitlab-event": "Push Hook",
    "x-gitlab-token": gitlabSecret,
    "x-gitlab-event-uuid": "gitlab-build-1",
  });
  assert.equal(gitlabBuild.status, 200);
  const gitlabDeployment = await deploymentFor("fn-gl-consumer");
  assert.ok(gitlabDeployment, "a GitLab push creates a deployment");
  assert.equal(gitlabArchiveAuthorization, "Bearer gloas_proof", "the sealed GitLab token authenticates the archive");
  const gitlabBuildJob = await jobFor("gitlab-build-1", "fn-gl-consumer");
  assert.equal(gitlabBuildJob.status, "pending");
  // Simulate the token expiring between deliveries: the helper must refresh it
  // before fetching the archive, and persist the new sealed token.
  const sealedBefore = (
    await db
      .prepare("SELECT access_token FROM platform_vcs_installations WHERE project_id=?1 AND id=?2")
      .bind(projectA, gitlabInstallation.id)
      .first()
  ).access_token;
  await db
    .prepare("UPDATE platform_vcs_installations SET access_token_expiry_ms=?3 WHERE project_id=?1 AND id=?2")
    .bind(projectA, gitlabInstallation.id, Date.now() - 60_000)
    .run();
  const gitlabExpired = await webhook("gitlab", "Push Hook", gitlabBuildBody, {
    "x-gitlab-event": "Push Hook",
    "x-gitlab-token": gitlabSecret,
    "x-gitlab-event-uuid": "gitlab-build-2",
  });
  assert.equal(gitlabExpired.status, 200);
  assert.equal(gitlabRefreshes, 1, "the expired token is refreshed exactly once");
  assert.equal(
    gitlabArchiveAuthorization,
    "Bearer gloas_refreshed",
    "the refreshed token authenticates the archive",
  );
  const refreshed = await db
    .prepare("SELECT access_token,access_token_expiry_ms FROM platform_vcs_installations WHERE project_id=?1 AND id=?2")
    .bind(projectA, gitlabInstallation.id)
    .first();
  assert.notEqual(refreshed.access_token, sealedBefore, "the refreshed token is re-sealed");
  assert.ok(refreshed.access_token_expiry_ms > Date.now(), "the refreshed expiry is persisted");
  await db
    .prepare("UPDATE platform_compute_deployments SET status='failed' WHERE project_id=?1 AND id=?2")
    .bind(projectA, gitlabDeployment.id)
    .run();
  await readyJob(gitlabBuildJob);
  const gitlabStatus = await request(`/vcs/jobs/${gitlabBuildJob.id}?refresh=1`);
  assert.equal(gitlabStatus.body.status, "failed", "a failed deployment fails its VCS job");
  assert.match(gitlabStatus.body.lastError, /build failed/);
  passed("vcs_job_refreshes_expired_token_and_applies_failure");

  await insertResource(projectA, "site", "site-gt-consumer", {
    name: "site-gt-consumer",
    buildRuntime: "node-22",
    installCommand: "",
    buildCommand: "",
    outputDirectory: "",
    installationId: giteaInstallation.id,
    providerRepositoryId: "1002",
    providerRepositoryName: "widgets",
    providerRepositoryOwner: "acme",
    providerBranch: "main",
  });
  await insertLink(projectA, "link-gt-consumer", giteaInstallation.id, "1002", "site", "site-gt-consumer");
  const giteaBuild = await webhook("gitea", "push", push(1002, 0, "main", "acme"), {
    "x-gitea-event": "push",
    "x-gitea-signature": createHmac("sha256", giteaSecret).update(push(1002, 0, "main", "acme")).digest("hex"),
    "x-gitea-delivery": "gitea-build-1",
  });
  assert.equal(giteaBuild.status, 200);
  const giteaDeployment = await deploymentFor("site-gt-consumer");
  assert.ok(giteaDeployment, "a Gitea push creates a site deployment");
  assert.equal(giteaArchiveAuthorization, "token gtoas_proof", "the sealed Gitea token authenticates the archive");
  passed("vcs_job_gitea_archive_and_token");

  await insertResource(projectA, "function", "fn-bb-consumer", {
    name: "fn-bb-consumer",
    runtime: "node-22",
    entrypoint: "src/index.js",
    installationId: bitbucketInstallation.id,
    providerRepositoryId: "acme/repo-bb",
    providerRepositoryName: "repo-bb",
    providerRepositoryOwner: "acme",
    providerBranch: "main",
  });
  await insertLink(projectA, "link-bb-consumer", bitbucketInstallation.id, "acme/repo-bb", "function", "fn-bb-consumer");
  const bitbucketBuildBody = JSON.stringify({
    repository: {
      full_name: "acme/repo-bb",
      name: "repo-bb",
      links: { html: { href: "https://bitbucket.org/acme/repo-bb" } },
    },
    push: {
      changes: [
        {
          created: false,
          closed: false,
          new: {
            type: "branch",
            name: "main",
            target: {
              hash: "abc123",
              message: "Proof",
              links: { html: { href: "https://bitbucket.org/acme/repo-bb/commits/abc123" } },
            },
          },
        },
      ],
    },
  });
  const bitbucketBuild = await webhook("bitbucket", "repo:push", bitbucketBuildBody, {
    "x-event-key": "repo:push",
    "x-hub-signature": "sha256=" + createHmac("sha256", bitbucketSecret).update(bitbucketBuildBody).digest("hex"),
    "x-request-uuid": "bitbucket-build-1",
  });
  assert.equal(bitbucketBuild.status, 200);
  const bitbucketDeployment = await deploymentFor("fn-bb-consumer");
  assert.ok(bitbucketDeployment, "a Bitbucket push creates a deployment");
  assert.equal(
    bitbucketArchiveAuthorization,
    "Bearer bboas_proof",
    "the sealed Bitbucket token authenticates the archive",
  );
  passed("vcs_job_bitbucket_archive_and_token");

  // A branch that is not the configured deployment branch is recorded but
  // creates no deployment.
  const branchBody = push(555, 42, "feature/other");
  const branchPush = await signedPush(branchBody, "gh-other-branch");
  assert.equal(branchPush.status, 200);
  const branchJob = await jobFor("gh-other-branch", "fn-a");
  assert.equal(branchJob.status, "done");
  assert.match(branchJob.last_error, /not for the configured deployment branch/);
  const branchStatus = await request(`/vcs/jobs/${branchJob.id}`);
  assert.equal(branchStatus.body.deploymentStatus, null, "a non-deployment branch creates no deployment");
  passed("vcs_job_ignores_other_branches");

  // Missing and foreign installations never reach a provider.
  await insertResource(projectA, "function", "fn-missing-install", {
    name: "fn-missing-install",
    runtime: "node-22",
    entrypoint: "src/index.js",
    installationId: "removed-installation",
    providerRepositoryId: "555",
    providerBranch: "main",
  });
  await insertLink(projectA, "link-missing-install", "install-a", "555", "function", "fn-missing-install");
  await insertResource(projectA, "function", "fn-foreign-install", {
    name: "fn-foreign-install",
    runtime: "node-22",
    entrypoint: "src/index.js",
    installationId: "install-b",
    providerRepositoryId: "555",
    providerBranch: "main",
  });
  await insertLink(projectA, "link-foreign-install", "install-a", "555", "function", "fn-foreign-install");
  const isolationPush = await signedPush(push(555, 42, "main"), "gh-installation-isolation");
  assert.equal(isolationPush.status, 200);
  for (const resource of ["fn-missing-install", "fn-foreign-install"]) {
    const job = await jobFor("gh-installation-isolation", resource);
    assert.equal(job.status, "done", `${resource} has no token to use`);
    assert.match(job.last_error, /installation/);
    assert.equal(await deploymentFor(resource), null, `${resource} creates no deployment`);
  }
  assert.equal(gitlabRefreshes, 1, "no foreign installation triggers a refresh");
  passed("vcs_job_missing_and_foreign_installation_denied");

  // --- Job status surface and retention ----------------------------------
  const jobsList = await request("/vcs/jobs");
  assert.equal(jobsList.status, 200);
  assert.ok(jobsList.body.total > 0);
  assert.ok(jobsList.body.jobs.every((job) => job.projectId === projectA));
  assert.ok(jobsList.body.jobs.every((job) => job.payload === undefined));
  const readJob = await request(`/vcs/jobs/${githubBuildJob.id}`, { key: keyReadOnly });
  assert.equal(readJob.status, 200, "a read-only key can read job status");
  assert.equal(readJob.body.$id, githubBuildJob.id);
  const crossJob = await request(`/vcs/jobs/${githubBuildJob.id}`, { project: projectB, key: keyB });
  assert.equal(crossJob.status, 404);
  assert.equal(crossJob.body.type, "job_not_found");
  const unauthenticatedJob = await request(`/vcs/jobs/${githubBuildJob.id}`, { key: null });
  assert.equal(unauthenticatedJob.status, 401);
  const oldPending = Date.now() - 8 * 86_400_000;
  await db
    .prepare(
      "INSERT INTO platform_vcs_jobs(project_id,id,provider,kind,event,payload,status,attempts,available_at_ms," +
        "lease,lease_until_ms,last_error,created_at_ms,finished_at_ms,created_at,updated_at) " +
        "VALUES(?1,'old-pending-job','github','build','push',?2,'processing',1,0,'stale-lease',?3,'',?,NULL,?,?)",
    )
    .bind(projectA, JSON.stringify({ branch: "main" }), Date.now() + 3_600_000, oldPending, stamp, stamp)
    .run();
  await db
    .prepare(
      "INSERT INTO platform_vcs_jobs(project_id,id,provider,kind,event,payload,status,attempts,available_at_ms," +
        "lease,lease_until_ms,last_error,created_at_ms,finished_at_ms,created_at,updated_at) " +
        "VALUES(?1,'recent-terminal-job','github','webhook','push',?2,'done',1,0,'',0,'',?,?,?,?)",
    )
    .bind(projectA, JSON.stringify({ branch: "main" }), Date.now(), Date.now() - 60_000, stamp, stamp)
    .run();
  await noopDelivery();
  for (const [id, expected] of [
    ["old-pending-job", 0],
    ["recent-terminal-job", 1],
    ["old-vcs-job", 0],
  ]) {
    const row = await db.prepare("SELECT count(*) AS total FROM platform_vcs_jobs WHERE project_id=?1 AND id=?2").bind(projectA, id).first();
    assert.equal(row.total, expected, `${id} retention`);
  }
  passed("vcs_job_status_and_retention");

  // --- Entire delivery token expiry --------------------------------------
  const entirePayload = JSON.stringify({
    event: { type: "installation.created", payload: {} },
    installation_id: "42",
  });
  const now = Math.floor(Date.now() / 1000);
  const entireClaims = {
    iss: "https://entire.example",
    aud: ["plugin-proof"],
    exp: now + 300,
    iat: now - 10,
    jti: "entire-proof-1",
  };
  const entireValid = await webhook("entire", "", entirePayload, {
    authorization: "Bearer " + entireToken(entireClaims),
    "x-entire-delivery": "entire-delivery-1",
  });
  assert.equal(entireValid.status, 200);
  for (const claims of [
    { ...entireClaims, exp: undefined, jti: "entire-no-exp" },
    { ...entireClaims, iat: undefined, jti: "entire-no-iat" },
    { ...entireClaims, iat: now - 7200, exp: now + 300, jti: "entire-too-long" },
  ]) {
    const rejected = await webhook("entire", "", entirePayload, {
      authorization: "Bearer " + entireToken(claims),
      "x-entire-delivery": "entire-bad",
    });
    assert.equal(rejected.status, 401, "Entire token without a bounded lifetime is rejected");
  }
  passed("entire_token_requires_exp_iat_and_bounded_lifetime");

  // --- Receipt claim and installation writes are one batch --------------
  const entireAuthorize = await request("/vcs/entire/authorize", { ...consoleCaller, parse: false });
  assert.equal(entireAuthorize.status, 301);
  const entireState = new URL(entireAuthorize.headers.get("location")).searchParams.get("state");
  assert.ok(entireState);
  const receiptToken = entireToken({
    iss: "https://entire.example",
    aud: ["plugin-proof"],
    exp: now + 300,
    iat: now - 10,
    installation_id: "entire-install-1",
    project: "entire-org",
    state: entireState,
    jti: "entire-receipt-f08",
  });
  const receiptPath =
    "/vcs/entire/callback?receipt=" + encodeURIComponent(receiptToken) + "&state=" + encodeURIComponent(entireState);
  await db.exec(
    "CREATE TRIGGER vcs_forced_failure BEFORE INSERT ON platform_outbox " +
      "WHEN NEW.project_id='vcs-project-a' AND NEW.event LIKE 'vcs.installations.%' " +
      "BEGIN SELECT RAISE(ABORT, 'forced outbox failure'); END;",
  );
  // Successful callbacks keep their consumed claim until the retention sweep; the
  // scenario below counts them (four providers). Capture the count so the failed
  // callback is checked for leaving *its own* claim behind, not for clearing
  // claims that earlier callbacks legitimately own.
  const locksBeforeFailure = await db
    .prepare(
      "SELECT count(*) AS total FROM platform_vcs_state_locks WHERE project_id=?1 AND lock_key LIKE 'state-%'",
    )
    .bind(projectA)
    .first();
  const forced = await request(receiptPath, { key: null, session: ownerSession });
  assert.equal(forced.status, 500, "the forced outbox failure fails the callback");
  const locksAfterFailure = await db
    .prepare(
      "SELECT count(*) AS total FROM platform_vcs_state_locks WHERE project_id=?1 AND lock_key LIKE 'state-%'",
    )
    .bind(projectA)
    .first();
  assert.equal(locksAfterFailure.total, locksBeforeFailure.total, "a failed batch releases the state claim");
  const receiptsAfterFailure = await db
    .prepare(
      "SELECT count(*) AS total FROM platform_vcs_state_locks WHERE project_id=?1 AND lock_key LIKE 'receipt-%'",
    )
    .bind(projectA)
    .first();
  assert.equal(receiptsAfterFailure.total, 0, "a failed batch releases the receipt claim");
  const installationsAfterFailure = await db
    .prepare("SELECT count(*) AS total FROM platform_vcs_installations WHERE project_id=?1 AND provider='entire'")
    .bind(projectA)
    .first();
  assert.equal(installationsAfterFailure.total, 0, "the installation was rolled back with the outbox");

  await db.exec("DROP TRIGGER vcs_forced_failure");
  const retriedReceipt = await request(receiptPath, { key: null, session: ownerSession, parse: false });
  assert.equal(retriedReceipt.status, 301, "the same receipt succeeds after the transient failure");
  const entireInstallation = await db
    .prepare("SELECT id FROM platform_vcs_installations WHERE project_id=?1 AND provider='entire'")
    .bind(projectA)
    .first();
  assert.ok(entireInstallation, "the installation is attached on retry");
  const stateLocks = await db
    .prepare("SELECT count(*) AS total FROM platform_vcs_state_locks WHERE project_id=?1 AND lock_key LIKE 'state-%'")
    .bind(projectA)
    .first();
  const receiptLocks = await db
    .prepare("SELECT count(*) AS total FROM platform_vcs_state_locks WHERE project_id=?1 AND lock_key LIKE 'receipt-%'")
    .bind(projectA)
    .first();
  assert.equal(stateLocks.total, 4, "each provider callback claims its state exactly once");
  assert.equal(receiptLocks.total, 1, "the Entire receipt is claimed exactly once");
  const entireOutbox = await db
    .prepare("SELECT count(*) AS total FROM platform_outbox WHERE project_id=?1 AND event=?2")
    .bind(projectA, `vcs.installations.${entireInstallation.id}.create`)
    .first();
  assert.equal(entireOutbox.total, 1, "the outbox row is written once");
  const replayedReceipt = await request(receiptPath, { key: null, session: ownerSession });
  assert.equal(replayedReceipt.status, 400);
  assert.equal(replayedReceipt.body.type, "general_argument_invalid");
  assert.equal(
    (
      await db
        .prepare("SELECT count(*) AS total FROM platform_vcs_installations WHERE project_id=?1 AND provider='entire'")
        .bind(projectA)
        .first()
    ).total,
    1,
    "a receipt replay writes no second installation",
  );
  passed("receipt_claim_and_installation_write_are_atomic");

  // --- Provider redirects fail closed ------------------------------------
  redirectProviderCalls = true;
  const redirected = await request("/vcs/github/installations/install-a/providerRepositories?type=runtime");
  redirectProviderCalls = false;
  assert.equal(redirected.status, 400);
  assert.equal(redirected.body.type, "general_provider_failure");
  assert.equal(evilRedirectHits, 0, "the bearer token never reaches the redirect target");
  passed("provider_redirects_do_not_forward_tokens");

  // --- Webhook body cap --------------------------------------------------
  const oversized = await webhook("github", "push", "x".repeat(1_048_577), {
    "x-github-event": "push",
  });
  assert.equal(oversized.status, 413);
  passed("webhook_body_size_enforced_before_buffering");

  process.stdout.write(
    JSON.stringify({ suite: "vcs-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}