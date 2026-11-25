# Legacy API compatibility and response-format versioning

Read-only audit of the reference API compatibility surface against the Rust
Worker. It covers `X-Appwrite-Response-Format` (response and request filters),
the `X-Appwrite-Project` / `X-Appwrite-Key` / cookie credential aliases, `/v1`
route aliases, legacy response models, deprecated fields and scopes, old SDK
expectations, backward-compatible authentication, and GraphQL deprecations.

- **Snapshot:** started at `HEAD 2c1b247603` and ended at `2db9504eee`,
  2026-11-24, working tree heavily modified by
  other agents (231 modified/untracked paths at the end of the audit). The
  reference PHP tree is stable; the Rust tree changed several times during the
  audit. `crates/fullboard/worker/src/project/model.rs` was stable
  (`SHA-256 c734a35360ac8f03…`), but every line number in this document is a
  snapshot and should be re-checked before editing.
- **Verified at:** `HEAD b836f9f5c6`, 2026-11-25T01:05Z, working tree dirty
  (111 paths) and still moving. The `compat` module was re-read at that
  snapshot; `compat-proof.sh` was **executed** and reported `51 passed; 0
  failed`. The Worker was not built or deployed; PHP is not installed, so the
  OpenAPI/SDK generator and the PHP filter unit tests were not run. Source
  claims below without a proof citation are static reads, not parity results.
- **No secrets:** no token, key, cookie value, or environment value is
  reproduced.
- **No code, config, RFC, or existing document was modified.** This file is the
  only output.

## Status

> Post-audit implementation note; the findings below are the audit snapshot.

| Surface | State | Location |
|---|---|---|
| Negotiation: `X-Appwrite-Response-Format`, `_APP_SYSTEM_RESPONSE_FORMAT` fallback, `X-Appwrite-Warning`, unknown values | Implemented and wired | `compat.rs` (`Plan::negotiate`), negotiated once in `lib.rs` per request; warning emitted in `lib.rs` |
| Response filters `V16`–`V30` (every model in the 44-model union, including lists) | Implemented; wired for project responses only | `compat.rs` (`shape_response`); `project/model.rs`, `project/directory.rs` call `shape_response_selected` |
| Request filters `V16`–`V27` (the 77 mappings, including the pre-1.5 query grammar) | Implemented; wired for `projects.create` only | `compat.rs` (`shape_request`); `project/directory/write.rs` |
| Runnable proof (V16/V27/V30, absent header, newer-header warning, unknown version) | 51 cases passing (executed 2026-11-25) | `crates/fullboard/migration/fixtures/compat-proof.sh` |

This closes R1, R3, R4, R6, R7, R8, R9, R10, R16 and R18 at the module level,
and R16/R3 at the route level: `lib.rs` negotiates the plan once and emits
`X-Appwrite-Warning`, and the project model/list/create/update paths shape
through `compat`. The remaining request-filter step is per-route wiring, still
owned elsewhere: one `shape_request` call before validation per route. Today
only `projects.create` calls it. R6/R7/R8/R9/R10/R18 remain unwired, so their
current route behaviour is unchanged. `http.rs::json_response_shaped` exists
but has no caller; the project paths call `compat::shape_response_selected`
directly.

Known gap: `V16`'s `schedulePrevious`/`scheduleNext` need the reference cron
evaluator and are emitted as empty strings (identical to the reference only when
`schedule` is empty).

Related documents, intentionally not duplicated here:

- [`api-mapping.md`](api-mapping.md) — reference action → Worker handler map.
- [`sdk-api-coverage.md`](sdk-api-coverage.md) — the 789 published SDK methods
  against Worker routes.
- [`console-api-coverage.md`](console-api-coverage.md) — Console call sites.
- [`e2e-coverage.md`](e2e-coverage.md) — the test surface.
- [`releases.md`](releases.md) — the release process that requires a new filter
  pair for every public API break.

## 1. Counts at audit snapshot

| Item | Count | Source |
|---|---:|---|
| Response model constants | 350 | `src/Appwrite/Utopia/Response.php` |
| Response model classes | 279 | `src/Appwrite/Utopia/Response/Model/*.php` |
| Models changed by at least one response filter | 44 | `src/Appwrite/Utopia/Response/Filters/V*.php` |
| Response-format filters | 15 (`V16`–`V30`) | `src/Appwrite/Utopia/Response/Filters/` |
| Request-format filters | 12 (`V16`–`V27`) | `src/Appwrite/Utopia/Request/Filters/` |
| Request-filter endpoint mappings | 77 (72 action ids + 5 in `V27`) | filter `case`/`match` arms |
| `httpAlias` declarations | 77 (76 literals + S3 wildcard) | `src/Appwrite/Platform/Modules/**` |
| Unique route-alias patterns | 57 (56 literals + S3 wildcard) | as above |
| Alias patterns missing in the Worker | 0 (was 2 before the relationship-alias rewrite) | `catalog_writes/indexes.rs` `Route::Alias` |
| Published project scopes | 117, of which 11 deprecated | `app/config/scopes/project.php` |
| Organization scopes | 4, none in the Worker catalog | `app/config/scopes/organization.php` |
| Account-key scopes | 3, none in the Worker catalog | `app/config/scopes/account.php` |
| SDK entries / platform groups | 26 / 4 | `app/config/sdks.php` |
| Locked SDK methods | 789 distinct `service.method` | `app/config/sdks/parameters.lock.json` |
| Deprecated SDK method blocks | 101 | `deprecated: new Deprecated(...)` |
| Compute specifications | 9 | `app/config/specifications.php` |

`app/config/specs/**` does not exist. `app/config/specifications.php` is the
compute-plan catalog (0.5–8 vCPU), not the API specification. The OpenAPI
document is generated on demand by `src/Appwrite/Platform/Tasks/Specs.php`.
The only SDK matrix file is `app/config/sdks.php` plus
`app/config/sdks/parameters.lock.json`; there is no static response-format
declaration in either.

## 2. How the reference versions a response

Every API request may carry `X-Appwrite-Response-Format`. When it is absent, the
server falls back to `_APP_SYSTEM_RESPONSE_FORMAT`. The value is compared with a
fixed set of bounds and one request filter and one response filter are added per
bound. Registration is in `app/controllers/general.php:1062` (request) and
`app/controllers/general.php:1123` (response).

A filter is a **backward** mapper: `V16` converts the 1.4 shape to 1.3, `V27`
converts the 2.0 shape to 1.9.5, and so on. The chain is cumulative: a request
for `1.8.0` runs `V30`, `V29`, `V28`, `V27`, `V26`, `V25`, `V24`, `V23`, `V22`,
`V21`, and `V19`, in that order. (`V20` starts below 1.8.0 and `V18` below
1.6.0.)

When the requested format is **newer** than the server, the reference adds:

```text
X-Appwrite-Warning: The current SDK is built for Appwrite <format>. However,
the current Appwrite server version is <APP_VERSION_STABLE>. ...
```

(`app/controllers/general.php:1170-1177`).

The current server and Worker both report `2.7.2`
(`app/init/constants.php:116`, `crates/fullboard/worker/src/http.rs:5`). For
`2.7.2`, only `V30` runs, so the current shape plus the project `ldap` removal
is the reference contract.

### 2.1 Response filter matrix

“Worker” means the response is shaped by code in
`crates/fullboard/worker/src/project/model.rs` or another format-aware module.
It does **not** mean the current response happens to look like the old model.

| Bound | Ref. filter | Versioned models | Worker status |
|---|---|---|---|
| `< 1.4.0` | `V16` | deployment, execution, function, project, variable | **Partial** — project and variable only |
| `< 1.5.0` | `V17` | project, user, membership, session, token, webhook | **Partial** — project only |
| `< 1.6.0` | `V18` | function, execution, project, runtime | **Partial** — project only |
| `< 1.7.0` | `V19` | function, deployment, proxy rule, migration, project, provider repository, template variable, variable | **Partial** — project and variable only |
| `< 1.8.0` | `V20` | document, row | **No-op in reference**; nothing to port |
| `< 1.9.0` | `V21` | account, user, project, platform, site, function, document, row | **Partial** — project and project-platform only |
| `< 1.9.1` | `V22` | project, webhook | **Partial** — project only |
| `< 1.9.2` | `V23` | membership, project, email template, mock number | **Partial** — project only |
| `< 1.9.3` | `V24` | ephemeral key | **Missing** |
| `< 1.9.4` | `V25` | OAuth2 OIDC | **Present** (`project/oauth2.rs:172-182`) |
| `< 1.9.5` | `V26` | project, project list | **Single project only**; list/directory missing |
| `< 2.0.0` | `V27` | execution, migration | **Missing** |
| `< 2.3.0` | `V28` | project | **Present** via `Format::shape` (`model.rs:67-78`) |
| `< 2.4.0` | `V29` | project | **Present** via `Format::shape` |
| `< 2.8.0` | `V30` | project | **Present** via `Format::shape` |

The Worker now has a central response shaper, `compat::shape_response`, that
implements every one of these 44 models and their list variants, and the proof
exercises V16–V30. It is wired only for project responses: `project/model.rs`
and `project/directory.rs` call `compat::shape_response_selected`, covering
`/v1/project`, `/v1/projects`, project create/update, and the project list.
Executions, deployments, functions, sites, users/accounts, sessions,
memberships, webhooks, migrations, ephemeral keys, documents/rows, email
templates, mock numbers, proxy rules, provider repositories, runtimes and
tokens still keep the 2.7.2 shape on the wire. The project's own previous
`legacy_project` branch has been removed in favour of `V26`; do not restore
both.

### 2.2 Request filter matrix

Every mapping in this matrix is implemented in `compat.rs::shape_request` and
covered by the proof at the module level. The status column records whether a
route applies it today; only `projects.create` wires `shape_request`.

| Bound | Filter | Endpoint mappings | Worker wired status |
|---|---|---|---|
| `< 1.4.0` | `V16` | 3 | **Not wired** (`functions.create`, `functions.update`, `functions.createExecution`) |
| `< 1.5.0` | `V17` | 27 | **Not wired** — old query strings and `passwordAgain` |
| `< 1.6.0` | `V18` | 2 | **Not wired** |
| `< 1.7.0` | `V19` | 10 | **Not wired** — variables response only; no request mapping |
| `< 1.8.0` | `V20` | 2 | **Not wired** — default relationship select |
| `< 1.9.0` | `V21` | 22 | **Not wired** |
| `< 1.9.1` | `V22` | 8 | **Not wired** — key scopes, controls, webhooks |
| `< 1.9.2` | `V23` | 10 | **Not wired** — auth/service controls, policies/templates |
| `< 1.9.3` | `V24` | 1 | **Not wired** — `keyId` default |
| `< 1.9.4` | `V25` | 2 | **Not wired** — `variableId` default |
| `< 1.9.5` | `V26` | 1 | **Wired** for `projects.create` (extra metadata ignored) |
| `< 2.0.0` | `V27` | 5 (`match`, not `case`) | **Not wired** — `users.createJWT` `recent` and migrations |

Seven `Format::read` calls in six files read the format header (plus
`account/jwts.rs`, which reads the header directly for the legacy `sessionId:
recent` spelling):

```text
crates/fullboard/worker/src/project.rs:326,367
crates/fullboard/worker/src/project/compute/variables.rs:115
crates/fullboard/worker/src/project/directory.rs:236
crates/fullboard/worker/src/project/directory/transfers.rs:72
crates/fullboard/worker/src/project/templates.rs:95
crates/fullboard/worker/src/project/model.rs:49
```

`account/jwts.rs:191` reads the header separately for the legacy `sessionId:
recent` spelling. No other module does.

## 3. SDK matrix and old expectations

`app/config/sdks.php` declares 26 SDK entries in four platform groups:

| Group | Entries | Current versions |
|---|---|---|
| Client | web, flutter, apple, android, react-native, unity, graphql, rest | 29.3.0, 28.4.0, 21.3.0, 31.3.0, 3.3.0, 0.13.0, “October 2021”, empty |
| Server | nodejs, php, python, ruby, go, dotnet, dart, kotlin, swift, rust, graphql, rest | 31.3.0, 32.4.0, 27.3.0, 30.3.0, v7.20.0, 11.3.0, 31.3.0, 24.3.0, 23.4.0, 0.24.0 |
| Console | web, cli | 22.4.0, 28.13.3 |
| Static | agent-skills, cursor-plugin, claude-plugin, codex-plugin | 0.3.0, 0.2.0, 0.1.0, 0.1.1 |

The 789-method lock is split client 217 / console 787 / server 742, union 789.
The published current SDKs send `X-Appwrite-Response-Format: 2.7.2` (16
checked-in changelogs say so; `agent-skills`, `cli`, and `console` do not carry
that line). The historical major formats in the changelog corpus are
`2.7.2`, `2.7.0`, `2.6.2`, `2.5.0`, `2.3.0`, `2.2.0`, `2.0.0`, and `1.9.5`.
Fifteen of the 16 platform changelogs contain a `1.9.5` entry (all but unity’s
file), so 1.9.5 is
still a meaningful deployed format even though it is no longer current.

Impact by format:

| Requested format | Filters that run | Worker impact |
|---|---|---|
| `2.7.2` / `2.6.2` / `2.5.0` | `V30` | Project `ldap` removal only; project paths are shaped. Non-format risks remain (admin mode, aliases, keys). |
| `2.4.0` | `V30` | Same as 2.7.2 for this bound. |
| `2.3.0` | `V29`, `V30` | Project `passkey` and `ldap` removal; Worker shapes projects. Low response risk. |
| `2.2.0` | `V28`–`V30` | Project `devKeys: []`; Worker shapes. Low response risk. |
| `2.0.0` | `V28`–`V30` | Current execution model (`resourceId`) matches 2.0; project shaped. Low. |
| `1.9.5` | `V27`–`V30` | **High**: execution `functionId`, migration flattening missing (the rest is project-only). |
| `1.9.4`–`1.9.0` | `V26`–`V30`, adding `V25`/`V24`/`V23`/`V22` as the version drops | **High**: project legacy object, ephemeral key, webhooks, memberships, email templates, mock numbers. |
| `1.8.0` | `V21`–`V30` | **Very high**: adds functions/sites `specification`, users/accounts `impersonator`, platforms, deployments. This is also the generator default (see R2). |
| `1.7.x` | `V20`–`V30` (`V19` starts below 1.7.0) | **Very high**: deployment `size`/`buildTime`, function `deployment`, proxy rules, variables. |
| `1.6.x` | `V19`–`V30` | **Very high**: execution status/scheduledAt, function scopes. |
| `1.5.x` | `V18`–`V30` | **Very high**: sessions, memberships, users, webhooks. |
| `1.4.0` exactly / below 1.4 | `V17`–`V30` / `V16`–`V30` | **Very high**: old deployment/execution/function field names, project `providers`/`domains`. |

The three checked-in SDK snapshots in `public/sdk-web`, `public/sdk-console`,
and `public/sdk-project` send `1.0.0`
(`public/sdk-web/client.ts:106` and its two siblings), so they exercise the
whole legacy chain if they are used.

## 4. Headers, cookies, and backward-compatible auth

### 4.1 Credential headers and cookies

| Surface | Reference | Rust Worker | Result |
|---|---|---|---|
| `X-Appwrite-Project` | header or `project` param, then path alias | query then header, default `console` (`access.rs:299-310`) | Works; body-param precedence differs |
| `X-Appwrite-Key` | `standard_`, `ephemeral_`, `dynamic_`, `account_`, `organization_`, or unprefixed | `standard_`, `ephemeral_`, `dynamic_`, `organization_`, or unprefixed (`access.rs:587-590`); `account_` is answered `401` | Organization keys authenticate; account keys are not decoded |
| `X-Appwrite-JWT` | HS256, current + older `_APP_OPENSSL_KEY_V*` | same (`jwt.rs`, `access.rs:625-645`) | Works, including legacy no-`projectId` session-bound tokens |
| `X-Appwrite-Session` | SSR session header | same (`session.rs:254`) | Works |
| `X-Fallback-Cookies` | JSON cookie map | same (`session.rs:192-204, 258-275`) | Works |
| `X-Appwrite-Device` / `a_device_<project>` | account-switch device | same (`account/devices.rs`) | Works |
| `a_session_<project>` | primary session cookie | same (`session.rs:216-243`) | Works |
| `a_session_<project>_legacy` | legacy cookie twin | same (`session.rs:230,256`) | Works |
| `a_jwt_console` | preview JWT cookie | same (`static_sites/preview.rs:10`) | Works |
| `a_oauth2_<project>` | OAuth2 nonce cookie | same (`account/oauth2/start.rs:266,283`) | Works |
| `X-Appwrite-Mode: admin` | console session acts on a target project | console proof + project `GRANTED` (`access.rs:347-371`) | Works for project scopes; account scopes still denied |
| `X-Appwrite-User` | account API key binding | not read | **Missing** (R13) |
| `X-Appwrite-Organization` | organization API key binding | required for `organization_` keys (`access.rs:467-518`) | Works for organization keys |
| `X-Appwrite-Reason` | percent-decoded, validated, recorded on audit | not read | **Missing** (R14) |
| `X-Appwrite-ID` | upload/deployment pre-generated ID | same (`storage/files/upload.rs`, `compute/uploads.rs`) | Works |
| `X-Appwrite-Timestamp` | transaction conflict guard | same (`records/writes.rs`) | Works |
| `X-Appwrite-Locale` | localized responses | same (`locale.rs`) | Works |

Cookie attributes now match the reference on the non-localhost path: primary and
legacy cookies carry `Path=/`, `HttpOnly`, `Domain=.<host>` and the primary
carries `SameSite=None`; localhost/IP stay host-only. That was recently fixed in
`session.rs:216-243` and is locked by
`crates/fullboard/migration/fixtures/session-lifecycle-proof.mjs:440-466`.

### 4.2 Legacy JWT acceptance

`access.rs:589-645` accepts all four reference shapes:

- project-bound JWT (`projectId`, `userId`, `sessionId`, `exp`);
- project-bound sessionless JWT (`projectId`, `userId`, `exp`);
- legacy no-`projectId` JWT **only with** a `sessionId`;
- an expired or ambiguous session is rejected via `platform_jwt_session_owners`.

This matches `app/init/resources/request.php:541-580` and the proof at
`session-lifecycle-proof.mjs:560-610`. The only difference is that Rust rejects a
JWT whose header carries `kid` (`crates/fullboard/worker/src/jwt.rs:65`), while
the reference decoder ignores `kid`. Appwrite-minted tokens do not carry `kid`,
so this is a low risk (see §8).

### 4.3 Old password hashes

`crates/fullboard/worker/src/account/password.rs` verifies every algorithm the
reference can import:

| Stored algorithm | Rust verifier | Notes |
|---|---|---|
| `argon2` (`argon2i`/`argon2id`) | `password.rs:101-116` | Rehash to Argon2id on login |
| `bcrypt` | `password.rs:117-120, 163-169` | Cost 4–16 |
| `md5` | `password.rs:121-124` | Hex compare |
| `sha` (sha1/224/256/384/512, sha512/224, sha512/256, sha3-*) | `password.rs:125-128, 188-201` | Version option honoured |
| `scrypt` | `password.rs:129-145` | Cost options honoured |
| `scryptMod` | `password.rs:146-153` | Firebase-style salt/signer key |
| `phpass` | `password.rs:154-160, 171-186` | `$P$`/`$H$`, or bcrypt fallback |

Email/password login rehashes a non-current hash to Argon2id
(`account/authenticate.rs:317-339`). The imported-hash proof in
`crates/fullboard/migration/fixtures/users-admin-proof.mjs:250-340` exercises
all seven algorithms. The verification cap now matches the import maximum:
Argon2 memory is accepted up to 256 MiB, `t_cost` up to 10 and `p_cost` up to 8
(`crates/fullboard/worker/src/account/password.rs:22-24,106`). The reference
accepts memory up to 262144 KiB and parallelism up to 16
(`src/Appwrite/Auth/Validator/Hash/Argon2.php:12-16`), so a hash with 9–16 lanes
still cannot log in (R19). The 64–256 MiB memory gap is closed.

### 4.4 Unprefixed and legacy keys

- An unprefixed key is treated as a standard key (`access.rs:519`), matching
  `src/Appwrite/Auth/Key.php:278` and the development-only
  `POST /v1/mock/api-key-unprefixed` fixture (`mock.rs:63`).
- `dynamic_…` is accepted as an alias for `ephemeral_…`
  (`access.rs:506`), matching `Key.php:223`.
- A standard key must be sent with a matching `X-Appwrite-Project`
  (`access.rs:523-526`), matching the reference `PROJECT_ID_MISSING` check.
- `organization_…` keys authenticate through `access.rs::organization_access`
  when the request carries `x-appwrite-organization`; the organization scope
  catalog is still absent from key creation (R13).
- `account_…` keys are answered `401 general_unauthorized` rather than `501`
  (`access.rs:589-594`); the account binding is not decoded (R13).

## 5. Deprecated routes, models, fields, and scopes

### 5.1 Route aliases

There are 77 `httpAlias` declarations (76 literal patterns plus the S3
wildcard). The Worker covers all 57 unique alias patterns; the two
relationship-update aliases that used to 404 are rewritten to the canonical
route.

| Alias pattern | Reference | Worker |
|---|---|---|
| `/v1/account/jwt`, `/v1/account/sessions`, `/v1/account/sessions/magic-url`, `/v1/account/sessions/phone`, `/v1/account/verification`, `/v1/account/verification/phone`, `/v1/account/mfa/challenge` | `Account/Http` actions | served (`account/authenticate.rs`, `phone.rs`, `email_tokens.rs`, `jwts.rs`, `mfa/challenges.rs`) |
| `/v1/functions/:functionId/deployments/:deploymentId[/build|/build/download|/builds/:buildId]` | `Functions/Http/Deployments/*` | served (`project/compute.rs`) |
| `/v1/migrations/csv` | `Migrations/Http/Migrations/CSV/Imports/Create.php` | served (`migrations.rs:64`) |
| `/v1/project/auth/{canonical,disposable,free,corporate}-emails` and `/v1/project/policies/deny-canonical-email` | `project/policies` | served (`project/policies.rs:174-183`) |
| `/v1/project/services/:id/status`, `/v1/project/protocols/:id/status` | `Project/Http/Project/Services|Protocols` | served (`project/controls.rs:14-27`) |
| `/v1/projects/:projectId` and the settings/keys/platforms/ldap/smtp/templates/videos aliases | `Project/Http` and `Projects/Http` | served (`project.rs:113-220`) |
| `/v1/projects/:projectId/webhooks[/:id[/signature]]` | `Webhooks/Http/Webhooks/*` | served (`webhooks.rs:99-117`), with the project-resolution caveat in R12 |
| `/v1/proxy/rules/:ruleId/verification` | `Proxy/Http/Rules/Status/Update.php` | served (`project/proxy.rs:51-57`) |
| `/v1/teams/:teamId/photo` | `Avatars/Http/Teams/Photo/*` | served (`avatars.rs:27-54`, `avatars/photo.rs:83-90`) |
| `/v1/vcs/github/installations/:id/providerRepositories/:repoId/detection` | `VCS/Http/Installations/...` | served (`vcs.rs:287-305`) |
| `/v1/databases/:databaseId/collections/:collectionId/attributes/:key/relationship` | `.../Attributes/Relationship/Update.php:43` | served — `catalog_writes/indexes.rs::Route::Alias` rewrites to the canonical `.../attributes/relationship/:key` |
| `/v1/tablesdb/:databaseId/tables/:tableId/columns/:key/relationship` | `.../Columns/Relationship/Update.php:38` | served — same rewrite |

### 5.2 Deprecated methods

There are 101 `deprecated: new Deprecated(...)` blocks in the SDK metadata,
mostly the legacy `Databases` service replaced by `TablesDB`, the legacy
`Users` MFA endpoints, and the legacy `Databases` transaction endpoints. The
Worker serves the deprecated `/v1/databases` family through `Family::Legacy` in
`records.rs`, `catalog_writes.rs`, `schema_writes.rs`, and `transactions.rs`,
so the deprecated **route families** are present. [`sdk-api-coverage.md`](sdk-api-coverage.md)
now records 0 missing normal methods (731 fully served, 14 partial at its
23:34Z snapshot), so “deprecated” is a metadata state, not a routing gap. Their
**format compatibility** is a separate problem: unwired families still return
current models under old filters (R1/R8).

### 5.3 Deprecated fields

Only three current model fields are documented as deprecated:

| Model | Field | Reference | Worker |
|---|---|---|---|
| `Alert` | `critical` | `Model/Alert.php:104` | present (`alerts.rs:376`) |
| `Monitor` | `critical` | `Model/Monitor.php:115` | present (`alerts.rs:432`) |
| `PlatformWeb` | `key` | `Model/PlatformWeb.php:45` | present on web and legacy platforms (`project/platforms.rs:461`) |

### 5.4 Deprecated scopes

The 11 deprecated project scopes are accepted by the Worker exactly as the
reference accepts them:

```text
policies.read              policies.write
collections.read           collections.write
attributes.read            attributes.write
documents.read             documents.write
execution.read             execution.write
assistant.read
```

`crates/fullboard/worker/src/project/keys/scopes.rs` matches
`app/config/scopes/lock.json` **117/117** for `project`; no scope is missing or
extra. `Scope::names()` in `access.rs:84-190` keeps the aliases that let a
deprecated scope authorize the replacement route:

| Deprecated key scope | Honoured by |
|---|---|
| `collections.read/write` | `TablesRead/TablesWrite` and `CollectionsRead/Write` |
| `attributes.read/write` | `ColumnsRead/Write` |
| `documents.read/write` | `RowsRead/Write` and `DocumentsRead/Write` |
| `execution.read/write` | `ExecutionsRead/Write` |
| `policies.read/write` | `PoliciesRead/Write` |
| `assistant.read` | accepted in key creation; no Assistant service exists |

The organization catalog is still not accepted at key creation: the four
scopes `organization.projects.keys.read`, `organization.projects.keys.write`,
`projects.read`, and `projects.write` are absent from
`project/keys/scopes.rs::PROJECT_SCOPES`, so a create/update that names them is
rejected even though an `organization_` key that already holds them
authenticates. The account catalog (`account`, `teams.read`, `teams.write`) is
also absent because account keys are not decoded.

## 6. GraphQL

Both sides expose `GET/POST /v1/graphql` and `POST /v1/graphql/mutation`
(`src/Appwrite/Platform/Modules/GraphQL/Http/GraphQL/{Get,Create}.php`,
`Mutation/Create.php`; `crates/fullboard/worker/src/graphql.rs:35-38`). The
Worker also supports:

- `x-sdk-graphql: true` wrapping (`graphql/transport.rs:43-100`);
- `application/graphql` bodies (`transport.rs:66`);
- `application/x-www-form-urlencoded` (`transport.rs:70-96`);
- multipart uploads with the GraphQL multipart map (`transport.rs:150+`);
- GET query/operationName/variables (`transport.rs:18-41`);
- read-only enforcement on GET (`graphql.rs:80-90`).

No `@deprecated` directive is emitted by either schema. `grep -i deprecated`
returns nothing in `src/Appwrite/GraphQL`, `src/Appwrite/Platform/Modules/GraphQL`,
or `crates/fullboard/worker/src/graphql*`; the three deprecated **model fields**
above are only described as deprecated in prose. GraphQL clients therefore see
the same non-deprecated schema on both sides. `X-Appwrite-Response-Format` is
ignored by both GraphQL endpoints, so there is no GraphQL versioning contract to
port. This area is a no-issue finding.

## 7. Findings — top 20 compatibility risks

Severity is impact on a client migrating from the reference to this Worker, not
security severity. “Affected SDK/version” names the oldest contract a client
would be sending, based on the changelog corpus.

### R1 — Response formats are applied to project responses only

| | |
|---|---|
| **Reference** | `app/controllers/general.php:1123-1177` registers `V30`…`V16`; filters in `src/Appwrite/Utopia/Response/Filters/`; release rule in `docs/releases.md:188` |
| **Rust** | `crates/fullboard/worker/src/compat.rs` implements all 15 bounds for the 44-model union; `project/model.rs:107-117` and `project/directory.rs:590-686` call `shape_response_selected`; `lib.rs:114-130` negotiates and emits the warning |
| **Status** | **Open for every non-project family.** Project list/get/create/update now shape through `V16`–`V30` |
| **Affected SDK/version** | Every SDK sending `1.8.0` or lower for a non-project response — the 1.x/2.x lines recorded in every platform changelog (including the 1.9.5 entries) and the checked-in 1.0.0 snapshots. Current 2.5–2.7.2 clients are not affected by this row. |
| **Impact** | 32 of 44 model constants still keep the 2.7.2 shape on the wire. Renames become missing fields (`functionId`→`resourceId`, `responseStatusCode`→`statusCode`, `buildLogs`→`buildStdout`, `size`→`sourceSize`, `security`→`tls`, `jwt`→`secret`). Removals become extra fields. Typed SDKs throw on missing required keys or silently read empty values. |
| **Fix** | Route the remaining families through `http::json_response_shaped` (defined, no caller) or a response wrapper keyed by the negotiated `Format`, passing the reference model name per endpoint. Keep the project paths as they are. Add a matrix test that runs one fixture per family through every bound, mirroring `tests/unit/Utopia/Response/Filters/`. |

### R2 — The SDK generator still pins `X-Appwrite-Response-Format: 1.8.0`

| | |
|---|---|
| **Reference** | `src/Appwrite/Platform/Tasks/SDKs.php:485`; `docs/releases.md:95` says the generated SDK sends `X-Appwrite-Response-Format: X.Y.Z` |
| **Rust** | no code involved; 1.8.0 is the worst legacy bound in R1 |
| **Affected SDK/version** | All 26 SDK entries if regenerated through `sdks` (web/server/CLI/static). |
| **Impact** | Regenerated SDKs would request 1.8.0 and receive current shapes for functions, sites, deployments, users, sessions, memberships, webhooks, migrations, and ephemeral keys. Even if the downstream generator overrides this value, the repository’s release task and release documentation disagree, so the next regeneration is unsafe. |
| **Fix** | Replace the literal with `APP_VERSION_STABLE` (or remove `setDefaultHeaders` and let the generator derive it from `setVersion($language['version'])`), then assert the emitted client header in the SDK generation test. |

### R3 — Project list/create/update/get previously skipped the `< 1.9.5` legacy expansion — **closed**

| | |
|---|---|
| **Reference** | `src/Appwrite/Utopia/Response/Filters/V26.php:21-36` applies to `MODEL_PROJECT` and `MODEL_PROJECT_LIST`; registered at `general.php:1138` |
| **Rust** | `project/directory.rs:590-604` (`project_model`) and `:648-686` (`project_response`) call `compat::shape_response_selected` with `ProjectRaw` for `format.before((1,9,5))`; `project/model.rs:107-117` does the same for `/v1/project`. `assets()` loads platforms, webhooks and keys. |
| **Status** | **Closed** for `/v1/project`, `/v1/projects`, project create/update and the project list. The old `legacy_project` branch is gone; `V26` is the only `< 1.9.5` expansion. |
| **Residual** | The conversion depends on `project_metadata`, `auth_policy`, platforms, webhooks and keys being loaded; a failed asset read fails the response rather than returning a partial legacy model. No proof exercises a `< 1.9.5` project list end to end; `compat-proof.sh` covers `V26` at the value level only. |

### R4 — Request filters are mostly unwired

| | |
|---|---|
| **Reference** | `app/controllers/general.php:1062-1099`; 12 filters, 77 endpoint mappings |
| **Rust** | `compat.rs::shape_request` ports all 12 filters and 77 mappings; only `project/directory/write.rs:51` calls `shape_request_selected` (`projects.create`). Per-route code still handles some old spellings by hand (`project/controls.rs`, `project/platforms.rs`, `project/compute/variables.rs`, `account/jwts.rs`). |
| **Status** | **Open.** The sub-cases below describe the route behaviour today. |
| **Affected SDK/version** | Per sub-case below, SDKs from `< 1.4` to `< 2.0` |
| **Impact** | 400s or silent data changes for old writes. The high-value sub-cases: |

| Old client sends | Reference mapping | Rust today |
|---|---|---|
| `POST /v1/project/keys` without `keyId` (SDK `< 1.9.3`) | `V24.php:21-26` fills `unique()` | `project/keys.rs::create` still requires `keyId` → 400 |
| `POST /v1/functions/:id/variables` without `variableId` (SDK `< 1.9.4`) | `V25.php:18-21` fills `unique()` | `project/compute/variables.rs` requires `variableId` → 400 |
| Migrations with `resourceId: "db:collection"` (SDK 1.9.5) | `V27.php:39-53` splits into `databaseId`/`collectionId` | `migrations/transfer.rs` requires `databaseId`/`collectionId` |
| Email template `type`/`replyTo` (SDK `< 1.9.2`) | `V23.php:91-105` renames | `project/templates.rs::update` reads only current fields; `_format` is unused |
| Webhook `security`/`httpUser`/`httpPass` (SDK `< 1.9.1`) | `V22.php:53-71` renames | `webhooks.rs` reads `tls`/`authUsername`/`authPassword`; old keys are ignored |
| Variables without `secret` (SDK `< 1.7`) | `V19.php:32-37` forces `secret=false` | `project/compute/variables.rs::fields` defaults `secret=true`; value is hidden and cannot be unset later |
| Legacy `GET .../build/download` (SDK `< 1.7`) | `V19.php:38-43` forces `type=output` | `project/compute/downloads.rs` defaults to `source`; wrong artifact |
| `functions.createExecution` with `data` (SDK `< 1.4`) | `V16.php:12-21` maps `data`→`body` | `project/function_executions/create.rs` has `body` only |
| `queries[]=equal("x","y")` (SDK `< 1.5`) | `V17.php:20-100` parses the old grammar | `database_queries.rs::QueryPlan::parse` accepts JSON query strings only |

**Fix:** add the per-route `shape_request_selected` call before validation,
starting with `keyId`, `variableId`, migration `resourceId`, template fields,
webhook fields, variable `secret`, and the download `type`. These are the paths
where the old SDK does not fail loudly but stores the wrong data.

### R5 — `mode=admin` on `access::require` routes — **closed**

| | |
|---|---|
| **Reference** | `app/init/resources/request.php:991-1006` selects admin mode; `app/controllers/shared/api.php:301-460` authorizes the console session over the target project |
| **Rust** | `access.rs:347-371` (`admin_access`): a console session is resolved through `project::console_proof`, the target project's `GRANTED` predicate is checked, and the project scopes an owner/admin/developer holds are admitted. Account scopes stay on the console project. |
| **Status** | **Closed** for routes that call `access::require` with project scopes (`/v1/users`, `/v1/teams`, `/v1/storage`, `/v1/presences`, avatars/photo). `Scope::Account` remains denied by design. |
| **Residual** | No end-to-end proof was run for admin mode on those four routes; `docs/console-api-coverage.md` still records the older 501 behaviour. |

### R6 — `< 1.9.3` ephemeral-key response shape is missing

| | |
|---|---|
| **Reference** | `src/Appwrite/Utopia/Response/Filters/V24.php:14-47`: strips `$id`/`$createdAt`/`$updatedAt`/`name`/`expire`/`sdks`/`accessedAt`, splits `ephemeral_<jwt>`, decodes `projectId`, returns `jwt` and `projectId` |
| **Rust** | `project/keys/ephemeral.rs` always returns the current object with `secret`; the `V24` mapper exists in `compat.rs` but no ephemeral-key route calls it |
| **Status** | **Open** |
| **Affected SDK/version** | SDKs `< 1.9.3` calling `createEphemeralKey` / legacy `POST /v1/projects/:projectId/jwts` |
| **Impact** | Old SDKs read `jwt` and `projectId`; both are absent, so the key cannot be used and typed models fail. |
| **Fix** | Thread `Format` into `keys::ephemeral::issue` and shape the response when `format.before((1,9,3))`, mirroring `V24`. |

### R7 — `< 2.0.0` execution and migration field names are missing

| | |
|---|---|
| **Reference** | `src/Appwrite/Utopia/Response/Filters/V27.php:12-55` |
| **Rust** | `project/function_executions.rs` returns current `resourceId`/`resourceType`; `migrations/jobs.rs` returns the stored current model. The `V27` mapper exists in `compat.rs` but neither route calls it. |
| **Status** | **Open** |
| **Affected SDK/version** | Every 1.9.5 SDK (15 of the 16 platform changelogs have a 1.9.5 line) |
| **Impact** | `Execution.functionId` is absent, so old execution lists/filters read empty; migration `resourceId`/`resourceType` and the legacy request format are rejected or mis-shaped. |
| **Fix** | Apply `V27` on execution/migration responses and the migration request mapping in R4. |

### R8 — `< 1.9.0` / `< 1.7` / `< 1.6` function, site, deployment shapes are missing

| | |
|---|---|
| **Reference** | `V21.php:73-92` (`buildSpecification`→`specification`), `V19.php:36-58` (`deployment`, `size`, `buildTime`), `V18.php:18-36` (drop `scopes`/`specification`, execution `scheduledAt`/status) |
| **Rust** | `project/compute.rs` and `crates/fullboard/compute_models.json` emit the current `buildSpecification`/`runtimeSpecification`/`deploymentId`/`sourceSize`/`buildDuration` fields; no compute route calls a response shaper |
| **Status** | **Open** |
| **Affected SDK/version** | SDKs `< 1.9.0` (1.8.0 generator default), `< 1.7.0`, `< 1.6.0` |
| **Impact** | Old function/site models require `specification`, `deployment`, `size`, and `buildTime`; current responses omit them and add newer fields. Deployment lists and function settings fail to decode. |
| **Fix** | Add these models to the central response shaper (R1), including list models; the source objects are already complete. |

### R9 — Legacy webhook shapes and write fields

| | |
|---|---|
| **Reference** | `V22.php:12-58` (`tls`→`security`, `authUsername`→`httpUser`, `authPassword`→`httpPass`, `secret`→`signatureKey`), `V17.php:20-70` (drop `enabled`/`logs`/`attempts`), request `V22.php:53-71` |
| **Rust** | `webhooks.rs` emits current `tls`/`authUsername`; the create/update parsers read current `tls`/`authUsername`/`authPassword`. `V22` exists in `compat.rs` but is not called. |
| **Status** | **Open** |
| **Affected SDK/version** | SDKs `< 1.9.1` and `< 1.5` |
| **Impact** | Old response fields are missing; old create/update calls silently lose `security`, `httpUser`, and `httpPass`, producing a webhook with the wrong transport/auth settings. |
| **Fix** | Add webhook response shaping for `V17`/`V22` and the request mapping; the current storage fields are already correct. |

### R10 — Pre-1.5 query-string syntax is not parsed

| | |
|---|---|
| **Reference** | `src/Appwrite/Utopia/Request/Filters/V17.php:20-100` converts `equal("attr","value")` and arrays into the JSON query form |
| **Rust** | `database_queries.rs::QueryPlan::parse` parses only JSON query strings; `compat::shape_request` ports the grammar but no route calls it |
| **Status** | **Open** |
| **Affected SDK/version** | SDKs `< 1.5` |
| **Impact** | Every list/get with legacy queries returns 400 `general_query_invalid`, so old clients cannot list documents, users, teams, buckets, files, functions, deployments, or logs. |
| **Fix** | Port the parser from `V17::parseQuery` and apply it per response format before query validation. |

### R11 — The two legacy relationship-update aliases returned 404 — **closed**

| | |
|---|---|
| **Reference** | `src/Appwrite/Platform/Modules/Databases/Http/Databases/Collections/Attributes/Relationship/Update.php:42-43` and `.../TablesDB/.../Columns/Relationship/Update.php:37-38` |
| **Rust** | `catalog_writes/indexes.rs::Route::lookup` matches `PATCH .../attributes/:key/relationship` / `.../columns/:key/relationship`, builds the canonical `.../relationship/:key` path and dispatches to `schema_writes::Route` (`lib.rs:239` runs `catalog_writes` before `schema_writes`). |
| **Status** | **Closed.** Both aliases return the canonical handler's response. |
| **Residual** | No fixture drives the two alias paths; the routing rewrite is a static read. |

### R12 — The webhook alias derives the project from the header, not the path

| | |
|---|---|
| **Reference** | `src/Appwrite/Platform/Modules/Webhooks/Http/Webhooks/Create.php:43`; alias project extraction at `app/init/resources/request.php:620-680` |
| **Rust** | `webhooks.rs::alias` rewrites the path, then `respond` compares `alias_project` with `access::request_project` (query/header/default `console`) and returns `Denial::ProjectNotFound` on a mismatch |
| **Status** | **Open** |
| **Affected SDK/version** | Old Console/alias clients calling `/v1/projects/:projectId/webhooks` without a matching `X-Appwrite-Project`, or with `X-Appwrite-Project: console` |
| **Impact** | 404 `project_not_found` even though the project ID is in the path; the legacy URL is not equivalent to the reference. |
| **Fix** | Use the alias path as the target project, like `projectIdFromPath`; only validate the header when it is present. |

### R13 — Account and organization API key types are rejected and their scope catalogs are absent

| | |
|---|---|
| **Reference** | `src/Appwrite/Auth/Key.php:304-360`; `app/config/scopes/organization.php` (4 scopes); `app/config/scopes/account.php` (3 scopes) |
| **Rust** | `access.rs:467-518` (`organization_access`) accepts an `organization_` key when `x-appwrite-organization` names its team and the target project belongs to that team. `access.rs:589-594` answers `account_` keys with `401`, not `501`. `project/keys/scopes.rs::PROJECT_SCOPES` lists only the 117 project scopes. |
| **Status** | **Partial** — organization authentication works; account keys and both non-project scope catalogs are absent |
| **Affected SDK/version** | Organization-key clients (Console organization API/CLI) and legacy account-key clients using `X-Appwrite-User` |
| **Impact** | `organization_…` keys authenticate for reads/writes their stored scopes name, but creating or updating an organization key with `organization.projects.keys.read/write`, `projects.read` or `projects.write` fails scope validation because those names are not in the project catalog. `account_…` keys and `X-Appwrite-User` are still unsupported. |
| **Fix** | Add a key-type-aware scope catalog (organization + account) to the create/update validator, and decode account keys with the `X-Appwrite-User` binding. |

### R14 — `X-Appwrite-Reason` is ignored

| | |
|---|---|
| **Reference** | `app/controllers/shared/api.php:723-727` percent-decodes and validates the reason, then records it on the audit entry |
| **Rust** | no read of `x-appwrite-reason` anywhere in `crates/fullboard/worker/src` (it is only an allowed CORS request header) |
| **Status** | **Open** |
| **Affected SDK/version** | Admin/audit clients and Console operations that send the reason |
| **Impact** | The audit reason is lost; an invalid reason is accepted rather than rejected with `general_argument_invalid`. |
| **Fix** | Read and validate the header in the request/audit layer, and persist it on the outbox/audit payload like `app/controllers/shared/api.php`. |

### R15 — `X-Debug-Fallback` is never emitted

| | |
|---|---|
| **Reference** | `app/init/resources/request.php:500-503` emits `false` for every request and `true` when `X-Fallback-Cookies` was used |
| **Rust** | no `X-Debug-Fallback` anywhere |
| **Status** | **Open** |
| **Affected SDK/version** | SSR/debug clients that detect whether the fallback cookie transport was used |
| **Impact** | Clients cannot distinguish cookie from fallback authentication; regression harnesses that assert the header fail. |
| **Fix** | Set the header in the session resolution path: `false` before resolution, `true` when `named_credential` used `x-fallback-cookies`. |

### R16 — The future-SDK warning header — **closed**

| | |
|---|---|
| **Reference** | `app/controllers/general.php:1170-1177` adds `X-Appwrite-Warning` when the requested format is newer than `APP_VERSION_STABLE` |
| **Rust** | `lib.rs:114-130` negotiates the plan, then sets `X-Appwrite-Warning` from `plan.warning` on every matched route; `compat.rs::Plan::negotiate` also reproduces the non-numeric-version edge case |
| **Status** | **Closed** at the response layer. Verified by `compat-proof.sh` (`proof_newer_header_warns`, `proof_unknown_version_applies_no_filter_and_warns`), which was executed. |
| **Residual** | The warning is set after `cors.apply`; a response returned before `handle_request` (proxy host, MQTT, OPTIONS, realtime upgrade) does not carry it, matching the reference's early-return shape only for 404s. |

### R17 — `X-Appwrite-Cache` coverage is narrower than the reference

| | |
|---|---|
| **Reference** | Documents (`Databases/.../Documents/XList.php:234`), presences (`Presences/HTTP/XList.php:168`), and the file cache path (`shared/api.php:868,900`) |
| **Rust** | `records.rs:544` only (document list cache); `/v1/account/sessions`, presences and file routes do not emit it |
| **Status** | **Open** |
| **Affected SDK/version** | All clients, mainly storage/document caches and observability |
| **Impact** | Clients and tests that read `X-Appwrite-Cache` cannot tell hit from miss on document/presence/file routes; cache behavior is invisible. |
| **Fix** | Emit the header from the shared cache path used by collections, presences, and files, not only `records.rs`. |

### R18 — `< 1.9.2` policy and email-template request fields are not mapped

| | |
|---|---|
| **Reference** | `src/Appwrite/Utopia/Request/Filters/V23.php:23-105`: `mfa`→`userMFA`, `alerts`→`enabled`, `limit`→`total`, template `type`→`templateId`, `replyTo`→`replyToEmail`, `replyToName`/`custom` removed |
| **Rust** | `project/policies.rs:74-166` defines current field names; `project/templates.rs:208` ignores the format and reads only current fields |
| **Affected SDK/version** | SDKs `< 1.9.2` |
| **Impact** | Old policy updates return 400 for missing required fields; old template updates are rejected or leave the template unchanged. |
| **Fix** | Add the `V23` request mapping before policy/template validation. |

### R19 — Legacy Argon2 hashes above the Worker’s verification cap cannot log in

| | |
|---|---|
| **Reference** | `src/Appwrite/Auth/Validator/Hash/Argon2.php:12-16`: memory ≤ 262144 KiB, time ≤ 10, threads ≤ 16 |
| **Rust** | `crates/fullboard/worker/src/account/password.rs:20,106`: rejects `m_cost × 1024 > 64 MiB` or `p_cost > 8` |
| **Affected SDK/version** | Any imported user with an Argon2 hash in the 64–256 MiB range or with 9–16 lanes |
| **Impact** | Login returns `user_invalid_credentials` even with the correct password; the user cannot rehash to the current parameters. |
| **Fix** | Raise the verification caps to the reference limits (with a bounded worker memory budget) or reject those hashes with a clear import error rather than a login failure. |

### R20 — Account/profile responses omit model-default and impersonation fields

| | |
|---|---|
| **Reference** | `Model/Account.php:81-121` documents defaults for `emailCanonical`, `emailIs*`, and `passwordPwned`; `Response.php:536-548` injects `impersonatorUserId` for the current account |
| **Rust** | `account/authenticate.rs:624-631` builds the base profile without those fields; `account/phone.rs:197`, `account/authenticate.rs:359`, and anonymous/phone/team-member paths use that base; `impersonatorUserId` is never set |
| **Affected SDK/version** | Phone/anonymous/team-member signup and impersonation clients; strict decoders in older SDKs |
| **Impact** | Response objects omit optional keys that the reference always emits, and impersonating `GET /v1/account` lacks `impersonatorUserId`; strict decoders can fail, and clients cannot tell who is impersonating. |
| **Fix** | Fill the model defaults on every profile creation path and inject `impersonatorUserId` when the caller is impersonating the account, as `Response::dynamic` does. |

## 8. Lower-priority observations

These do not make the top 20 but are real contract differences.

| # | Observation | Reference | Rust | Impact / fix |
|---|---|---|---|---|
| A1 | JWT `kid` header rejected | `Ahc\Jwt` ignores unknown headers | `jwt.rs:65` rejects any `kid` | Third-party/legacy tokens with `kid` fail; accept and ignore `kid` for HS256, or document the restriction. |
| A2 | `project` body/query precedence | body/query param first, then header (`request.php:633-640`) | query last, then header (`access.rs:303-310`) | A POST that sends `project` in the body and a different header resolves differently; rare. |
| A3 | Project providers below 1.4 keep `key` | `V16.php:84-92` removes `key` and keeps `name` | `model.rs:279-288` keeps both | Extra field is usually tolerated; remove `key` when `format.before((1,4,0))`. |
| A4 | Project nested webhooks below 1.9.5 | `V26.php:136-153` normalizes them | `model.rs:278` copies the stored array | Verify the stored array uses the expected current field names; shape it per `V26`/`V22`. |
| A5 | `X-Appwrite-Response-Format` parsing | `version_compare` on the raw header | percent-decodes and parses numeric triples (`model.rs:48-61`) | A malformed header applies all filters in PHP but none in Rust; reject malformed values or treat them as current. |
| A6 | `X-Appwrite-Session` response header | installer only | not emitted | Only the installer contract; add if the installer route is ported. |
| A7 | `X-SDK-Version` audit field | recorded on audit (`shared/api.php:717-718`) | not read | Audit rows lose SDK version; low. |
| A8 | `X-Appwrite-Timeout` | query timeout (`request.php:1223`) | ignored | Not an SDK response contract; low. |
| A9 | `X-Appwrite-Environment` | browser/platform hint | ignored | Cloud-only hint; low. |
| A10 | `X-Appwrite-Startup`/`X-Appwrite-Platform` | not used by the current API | allowed in CORS | No API effect. |

## 9. No issue found

The following were checked and are compatible as of this snapshot. “Compatible”
means the specific contract named, not full endpoint parity.

- **Current API version.** `2.7.2` in `app/init/constants.php:116` and
  `crates/fullboard/worker/src/http.rs:5`; `GET /v1/health/version` and the
  error body `version` field use the same value.
- **Current project model.** `project/model.rs:107-179` emits all 44 rules of
  `Model/Project.php` (including `authMethods`, `services`, `protocols`,
  `blocks`, `consoleAccessedAt`, `wafEnabled`) for the current format.
- **Project filters 2.3–2.7.2.** `Format::shape` removes `passkey` below 2.4.0,
  `ldap` below 2.8.0, and adds `devKeys: []` for 1.7–2.2
  (`project/model.rs:67-78`), matching `V28`–`V30`.
- **Project filters 1.4–1.9.4 on `/v1/project`.** `legacy_project` implements
  `V26`’s auth/service/protocol expansion, keys, platforms, OAuth providers,
  SMTP reply-to rename, legal fields, and `domains`
  (`project/model.rs:218-295`), with only the residual extras in A3/A4.
- **V25 OAuth2 OIDC.** `tokenURL`/`userInfoURL` → `tokenUrl`/`userInfoUrl`
  below 1.9.4 (`project/oauth2.rs:172-182`).
- **V21 project platforms.** `key`/`hostname`/`store` and native identifier
  fields below 1.9.0 (`project/platforms.rs:454-475`), including the legacy
  web-platform create/update branch (`:91-107`).
- **V16/V19 variable responses.** `resourceId` → `functionId` below 1.4 and
  `secret` removal below 1.7 (`project/compute/variables.rs:476-485`).
- **V22 key scopes default.** Missing `scopes` becomes `[]` below 1.9.1
  (`project/keys.rs:221-223`).
- **Deprecated project scopes.** 117/117 match with
  `app/config/scopes/lock.json`, including the 11 deprecated scopes; the
  `collections`/`attributes`/`documents`/`execution` aliases are honoured in
  `access.rs:84-190`.
- **Deprecated routes.** 55 of 57 alias patterns are served, and the deprecated
  route families are present (legacy `/v1/databases`, transactions, MFA
  recovery codes, account JWT, magic URL, phone session, verification, MFA
  challenge, migration CSV, team photo, VCS detection, proxy verification,
  project/keys/platforms/ldap/smtp/templates/videos, webhooks). Individual
  method gaps remain as counted in [`sdk-api-coverage.md`](sdk-api-coverage.md)
  (26 missing methods), not as alias gaps.
- **Legacy relation model names.** Attribute/Column and Document/Row endpoints
  use the same payload builders (`schema_writes.rs`, `records.rs`); the model
  name difference does not change JSON.
- **Session cookie transports.** Primary cookie, `_legacy` twin,
  `X-Appwrite-Session`, `X-Fallback-Cookies`, device cookie, preview cookie, and
  OAuth2 nonce cookie are all accepted; attributes match the proof at
  `session-lifecycle-proof.mjs:440-466`.
- **Legacy JWTs.** Project-bound, sessionless, legacy no-`projectId`, expired,
  and ambiguous-session tokens behave as the reference
  (`access.rs:589-645`; proof `:560-610`).
- **Unprefixed and `dynamic_` keys.** Accepted (`access.rs:506,519`), and the
  development-only unprefixed-key route is served (`mock.rs:63`).
- **Old password hashes.** Seven algorithms plus rehash-on-login
  (`account/password.rs`, `account/authenticate.rs:317-339`; proof
  `users-admin-proof.mjs:250-340`), with the R19 cap caveat.
- **Session and Device models.** `Session` fields are filled from
  `SESSION_FIELDS` plus `userId`/`userName`/`current`/`secret`
  (`account/sessions.rs:26-45,467-487`); the `Device` model matches
  `Model/Device.php`.
- **GraphQL.** Both endpoints, GET/POST, `x-sdk-graphql`, `application/graphql`,
  form and multipart transports are implemented; neither schema emits
  `@deprecated`, so there is no GraphQL deprecation gap.
- **CORS contract.** Allowed headers and the two exposed headers match
  `app/config/cors.php` (`cors.rs:10-17,77`).
- **Upload/transaction headers.** `X-Appwrite-ID` and
  `X-Appwrite-Timestamp` are read and validated
  (`storage/files/upload.rs`, `records/writes.rs`).
- **Fallback cookie payload.** `X-Fallback-Cookies` uses the same JSON map and
  cookie name (`session.rs:192-204`), and deletion uses an empty value with
  `Max-Age=0`.
- **2.0 execution model.** Current `resourceId`/`resourceType` matches the 2.0
  SDK, even though `V27` is missing for 1.9.5 (R7).
- **V20 document filter.** `src/Appwrite/Utopia/Response/Filters/V20.php` is a
  no-op in the reference; nothing needs porting.
- **Compute specification catalog.** `app/config/specifications.php` has nine
  plans; it is not an API response-format input and is not a missing “specs”
  file.

## 10. Suggested verification

1. Run the reference filter unit tests in `tests/unit/Utopia/Response/Filters`
   and `tests/unit/Utopia/Request/Filters` on the PHP tree.
2. For each bound in §2.1, issue the same fixture request with
   `X-Appwrite-Response-Format: <bound>` against reference and Worker and diff
   JSON key sets, not just values.
3. Add route assertions for the two missing aliases in R11 and the alias/header
   mismatch in R12.
4. Add a generated-SDK assertion that the client sends
   `X-Appwrite-Response-Format: 2.7.2`, not 1.8.0 (R2).
5. For R5, exercise `GET /v1/users`, `GET /v1/teams`, and
   `GET /v1/storage/buckets` with a console cookie plus
   `X-Appwrite-Mode: admin` and a target `X-Appwrite-Project`.
6. For R6/R7, call `POST /v1/project/keys/ephemeral`,
   `GET /v1/functions/:id/executions`, and `GET /v1/migrations` with
   `X-Appwrite-Response-Format: 1.9.5`/`1.9.2` and assert the old keys.
7. For R19, seed an Argon2 hash with `m=131072,t=4,p=3` and attempt an
   email/password login.

No commit was made; only this document was created.