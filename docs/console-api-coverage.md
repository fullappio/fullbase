# Console → Rust Worker API coverage

Read-only audit of the calls made by `apps/console` against the routes served by
`crates/fullboard/worker`.

- **Snapshot:** 2026-11-24T21:16Z, `HEAD f010aaf`, worker `src/` SHA-256
  `a8a969852a77db90882876f198c6bc77d217a0c83cf7e51a45c4839e35d885dd`.
  The worker working tree was being modified while this audit ran (new
  `avatars/`, `usage.rs`, `vcs.rs`, `alerts.rs`, `notifications.rs`, project
  stages/transfers landed mid-audit), so counts describe that snapshot only.
- **Not run:** Bun is not installed (`bun: not installed`); the Console was not
  built or executed. This is static source analysis, not runtime verification.
- **No secrets:** no token, key, cookie or environment value is reproduced here.

## Method

1. Enumerate `sdk.forConsole`, `sdk.forProject`, `sdk.forConsoleIn`,
   `sdk.forGrowth` and raw `client.call(...)` sites under `apps/console/src`.
2. Map each SDK service+method to its reference HTTP route from the PHP API in
   `src/Appwrite/Platform/Modules/**`.
3. Check each route/method against `crates/fullboard/worker/src/lib.rs` dispatch
   and each module's `lookup`/`matches`/`respond` table.
4. Count **unique Console `file:line` call sites**, not executions. A shared
   helper called by 150 screens counts once; the impact column notes where
   effective usage is much larger.

Status values:

- **Full** — the route is dispatched and handled by the worker.
- **Partial** — the service is served but one or more routes the Console calls
  are absent or read-only.
- **Missing** — the reference route exists (PHP module) and the worker has no
  implementation.
- **Frontend-only** — the Console calls it, but no route exists in this
  repository's PHP reference either. These are Appwrite Cloud control-plane
  APIs (`domains`, billing, `apps`, WAF, dedicated SQL DBs, AI agent) or newer
  APIs not in this fork. The self-hosted Console gates most of them by profile;
  they cannot be implemented from this reference.

## Summary by service

### Services with in-scope routes

| Service | Call sites | Methods | Full | Missing | Frontend-only | Status |
|---|---:|---:|---:|---:|---:|---|
| account | 158 | 60 | 124 | 0 | 34 | Full (in-scope); billing/payments are Cloud-only |
| project | 95 | 57 | 79 | 15 | 1 | **Partial** — SMTP, LDAP, video profiles |
| storage | 89 | 13 | 89 | 0 | 0 | Full |
| sites | 88 | 27 | 79 | 7 | 2 | **Partial** — templates, template/VCS deployments |
| functions | 77 | 27 | 70 | 7 | 0 | **Partial** — templates, template/VCS deployments |
| tablesDB | 70 | 60 | 66 | 0 | 4 | Full (in-scope); dedicated-DB migrations are Cloud-only |
| videos | 57 | 24 | 57 | 0 | 0 | Full |
| teams | 56 | 11 | 56 | 0 | 0 | Full |
| messaging | 54 | 36 | 54 | 0 | 0 | Full |
| avatars | 52 | 10 | 52 | 0 | 0 | Full route coverage (see note on project-scoped photos) |
| users | 37 | 27 | 35 | 2 | 0 | **Partial** — MFA update/delete |
| proxy | 27 | 11 | 27 | 0 | 0 | Full |
| projects | 26 | 9 | 5 | 0 | 21 | Stages full; add-ons/status are Cloud-only |
| documentsDB | 25 | 18 | 25 | 0 | 0 | Full |
| vectorsDB | 25 | 19 | 25 | 0 | 0 | Full |
| reviews | 23 | 12 | 23 | 0 | 0 | Full |
| console | 18 | 11 | 10 | 0 | 8 | Resources/scopes/templates full; regions/plans/suggestions Cloud-only |
| migrations | 17 | 12 | 17 | 0 | 0 | Full |
| monitors | 16 | 13 | 4 | 12 | 0 | **Partial** — reads only, no create/update/delete |
| vcs | 15 | 11 | 14 | 1 | 0 | **Partial** — `updateExternalDeployments` |
| webhooks | 13 | 6 | 13 | 0 | 0 | Full |
| locale | 12 | 4 | 12 | 0 | 0 | Full |
| usage | 8 | 2 | 8 | 0 | 0 | Full |
| presences | 6 | 3 | 6 | 0 | 0 | Full |
| notifications | 5 | 2 | 5 | 0 | 0 | Full |
| alerts | 5 | 3 | 5 | 0 | 0 | Full |
| organization | 4 | 3 | 4 | 0 | 0 | Full (projects + transfers) |
| tokens | 3 | 3 | 3 | 0 | 0 | Full |

**Overall totals (all services): 967 full, 44 missing, 554 frontend-only —
1,565 call sites, 706 distinct `service.method` pairs. Excluding frontend-only,
95.6% of Console call sites are served (967 / 1,011).**

### Frontend-only / Cloud control plane (not implementable from this reference)

| Service | Call sites | Methods | What it is |
|---|---:|---:|---|
| domains | 107 | 50 | Cloud custom domains + DNS records |
| organizations | 86 | 34 | Cloud billing, invoices, add-ons, credits |
| agent | 67 | 26 | AI assistant/agent service (`/v1/agent/**`) |
| apps | 59 | 15 | App distribution (`/v1/apps/**`) |
| postgresql | 31 | 17 | Dedicated PostgreSQL (Cloud) |
| mysql | 25 | 15 | Dedicated MySQL (Cloud) |
| analytics | 23 | 10 | Product analytics properties/metrics |
| oauth2 | 21 | 7 | OAuth2 provider-server consent/token/PAR endpoints |
| waf | 18 | 13 | Cloud firewall rules |
| backups | 16 | 9 | Dedicated DB backups |
| affiliates | 13 | 6 | Affiliate program |
| manager | 12 | 6 | Cloud account administration |
| activities | 3 | 2 | Audit/activity feed |
| zero | 2 | 1 | `/v1/account/zero` anonymous project claim |
| growth | 1 | 1 | Growth conversations |

## Missing routes (exact list)

All Console paths are relative to `apps/console/src`. The Rust owner is the
module that should add the route; dispatch is in
`crates/fullboard/worker/src/lib.rs`.

### A. Monitors — writes missing (`alerts.rs` is read-only)

`crates/fullboard/worker/src/alerts.rs` serves `GET /v1/alerts`,
`GET|PATCH /v1/alerts/:id`, `GET /v1/monitors`, `GET /v1/monitors/usage`,
`GET /v1/monitors/usage/:id` and `GET /v1/monitors/:id`. Every mutation the
Console calls is absent.

| Route | Console caller | Rust owner |
|---|---|---|
| `DELETE /v1/monitors/:monitorId` | `lib/react-query/hooks/monitors.ts:312` | `crates/fullboard/worker/src/alerts.rs` |
| `POST /v1/monitors/usage` | `lib/react-query/hooks/monitors.ts:210` | `crates/fullboard/worker/src/alerts.rs` |
| `PUT /v1/monitors/usage/:monitorId` | `lib/react-query/hooks/monitors.ts:267` | `crates/fullboard/worker/src/alerts.rs` |
| `POST /v1/monitors/http` | `lib/react-query/hooks/monitors.ts:216` | `crates/fullboard/worker/src/alerts.rs` |
| `POST /v1/monitors/dns` | `lib/react-query/hooks/monitors.ts:220` | `crates/fullboard/worker/src/alerts.rs` |
| `POST /v1/monitors/tcp` | `lib/react-query/hooks/monitors.ts:224` | `crates/fullboard/worker/src/alerts.rs` |
| `POST /v1/monitors/smtp` | `lib/react-query/hooks/monitors.ts:228` | `crates/fullboard/worker/src/alerts.rs` |
| `PUT /v1/monitors/http/:monitorId` | `lib/react-query/hooks/monitors.ts:260` | `crates/fullboard/worker/src/alerts.rs` |
| `PUT /v1/monitors/dns/:monitorId` | `lib/react-query/hooks/monitors.ts:262` | `crates/fullboard/worker/src/alerts.rs` |
| `PUT /v1/monitors/tcp/:monitorId` | `lib/react-query/hooks/monitors.ts:264` | `crates/fullboard/worker/src/alerts.rs` |
| `PUT /v1/monitors/smtp/:monitorId` | `lib/react-query/hooks/monitors.ts:266` | `crates/fullboard/worker/src/alerts.rs` |

`/monitors/{http,dns,tcp,smtp}` have no PHP route in this repo: only
`POST /v1/monitors/usage` and `PUT /v1/monitors/usage/:monitorId` exist in
`src/Appwrite/Platform/Modules/Alerts/Http/Monitors/`. The per-type paths come
from the Console's hand-written Monitors client
(`lib/appwrite/monitors/service.ts`), so they are missing from both; decide
whether to port the Cloud contract or keep the usage-monitor subset.

### B. Project settings — SMTP, LDAP, video profiles

`crates/fullboard/worker/src/project.rs` reads these fields in
`project/model.rs` but exposes no mutation route.

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/project/smtp` | `lib/react-query/hooks/smtp.ts:28` | `crates/fullboard/worker/src/project.rs` (new `project/smtp.rs`) |
| `POST /v1/project/smtp/tests` | `lib/react-query/hooks/smtp.ts:53` | `crates/fullboard/worker/src/project.rs` (new `project/smtp.rs`) |
| `PATCH /v1/project/ldap` | `lib/react-query/hooks/ldap.ts:73` | `crates/fullboard/worker/src/project.rs` (new `project/ldap.rs`) |
| `POST /v1/project/ldap/tests` | `lib/react-query/hooks/ldap.ts:84` | `crates/fullboard/worker/src/project.rs` (new `project/ldap.rs`) |
| `GET /v1/project/videos/profiles` | `lib/react-query/hooks/videos.ts:225` | `crates/fullboard/worker/src/project.rs` (new `project/videos.rs`) |
| `POST /v1/project/videos/profiles` | `lib/react-query/hooks/videos.ts:782` | `crates/fullboard/worker/src/project.rs` (new `project/videos.rs`) |
| `PATCH /v1/project/videos/profiles/:profileId` | `lib/react-query/hooks/videos.ts:781` | `crates/fullboard/worker/src/project.rs` (new `project/videos.rs`) |
| `DELETE /v1/project/videos/profiles/:profileId` | `lib/react-query/hooks/videos.ts:822` | `crates/fullboard/worker/src/project.rs` (new `project/videos.rs`) |

Reference routes exist in
`src/Appwrite/Platform/Modules/Project/Http/Project/SMTP/`,
`.../LDAP/` and `.../Videos/Profiles/`.

### C. Sites and Functions — templates and deployment sources

`crates/fullboard/worker/src/project/compute.rs:106` explicitly returns `None`
for `templates`; `POST .../deployments/template` and `.../deployments/vcs` are
not matched by the deployment router.

| Route | Console caller | Rust owner |
|---|---|---|
| `GET /v1/sites/templates` | `lib/react-query/hooks/sites.ts:1133` | `crates/fullboard/worker/src/project/compute.rs` |
| `GET /v1/sites/templates/:templateId` | `lib/react-query/hooks/sites.ts:1158` | `crates/fullboard/worker/src/project/compute.rs` |
| `POST /v1/sites/:siteId/deployments/template` | `lib/react-query/hooks/sites.ts:1588` | `crates/fullboard/worker/src/project/compute/uploads.rs` |
| `POST /v1/sites/:siteId/deployments/vcs` | `lib/react-query/hooks/sites.ts:1543` | `crates/fullboard/worker/src/project/compute/uploads.rs` |
| `GET /v1/functions/templates` | `lib/react-query/hooks/functions.ts:310` | `crates/fullboard/worker/src/project/compute.rs` |
| `GET /v1/functions/templates/:templateId` | `lib/react-query/hooks/functions.ts:462` | `crates/fullboard/worker/src/project/compute.rs` |
| `POST /v1/functions/:functionId/deployments/template` | `components/pages/projects/$projectId/functions/create/TemplateConfigView.tsx:356` | `crates/fullboard/worker/src/project/compute/uploads.rs` |
| `POST /v1/functions/:functionId/deployments/vcs` | `components/pages/projects/$projectId/functions/create/RepositoryConfigView.tsx:310` | `crates/fullboard/worker/src/project/compute/uploads.rs` |

Template catalog reference:
`src/Appwrite/Platform/Modules/Functions/Http/Templates/` and
`.../Sites/Http/Templates/`. The Console also calls the catalog with the
console client (no project), so the route must accept project `console` too.

### D. Users — MFA write routes

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/users/:userId/mfa` | `lib/react-query/hooks/users.ts:906` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) |
| `DELETE /v1/users/:userId/mfa/authenticators/:type` | `lib/react-query/hooks/users.ts:922` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) |

`GET /v1/users/:userId/mfa/factors` already works
(`account/mfa/factors.rs`). Reference:
`src/Appwrite/Platform/Modules/Users/Http/Users/MFA/`.

### E. VCS — one missing route

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/vcs/github/installations/:installationId/repositories/:repositoryId` | `lib/react-query/hooks/vcs.ts:609` | `crates/fullboard/worker/src/vcs.rs` (`Route::lookup` has no `Method::Patch` arm) |

This is the "external deployments" toggle. All other Console VCS calls
(installations, namespaces, repositories, branches, contents, detection,
create/delete) are served.

## Partial routes and behavioral gaps

These routes exist but do not yet deliver what the Console asks of them.

| Area | Gap | Worker code | Console impact |
|---|---|---|---|
| Monitors | Reads only; 11 write routes above missing | `crates/fullboard/worker/src/alerts.rs` | Monitoring UI can list and acknowledge but cannot create, edit or delete probes |
| Project | SMTP/LDAP reads exist in the model; no update/test routes | `crates/fullboard/worker/src/project.rs`, `project/model.rs` | "Save" on SMTP and LDAP settings 404s |
| Project | No video-profile CRUD | `crates/fullboard/worker/src/project.rs` | Video encoding profiles screen cannot list or save |
| Compute | Templates and template/VCS deployments absent | `project/compute.rs`, `project/compute/uploads.rs` | "Deploy from template" and Git/template deployment creation fail |
| Users | MFA update/delete absent | `account/users.rs` | Admin cannot require MFA or remove one factor |
| VCS | External-deployment PATCH absent | `vcs.rs` | Toggling external deployments fails |
| Records | `Query.regex` is rejected (`database_queries.rs` returns `Unsupported` → 501) | `database_queries.rs` | Table-filter "regex" operator (`lib/table-filters/operators.ts:327`) returns 501 |
| Records | `search` needs a fulltext index; search over a transaction view is 501 | `records.rs` ~L359 | Search screens degrade where no fulltext index is declared |
| Vectors | Similarity search / vector ordering not ported (see `rfc/migration-rust-cloudflare.md`) | `records.rs`, `database_queries.rs` | VectorsDB similarity queries are not usable |
| Storage | `zstd` compression and antivirus scanning return 501 | `storage/files/upload.rs` | Buckets set to zstd/antivirus reject uploads |
| Project model | No `oAuth2Server*` fields (none in the PHP model either) | `project/model.rs` | OAuth2-server settings screen reads defaults; the PATCH route has no reference |

## GraphQL

**The Console issues no GraphQL operations.** A search of `apps/console/src`
for GraphQL documents, `/v1/graphql` calls and `client.call(..., graphql)`
finds only documentation/API-explorer metadata, code highlighting and a
redirect route — no fixed query or mutation. So there is no Console-used field
set to compare directly.

The worker's schema is generated from the PHP reference
(`crates/fullboard/worker/build/graphql.rs` → `graphql-metadata.json`) and every
field resolves through `dispatch_rest` (`graphql.rs:211`). Fields therefore
exist for routes that the REST dispatcher does not serve, and fail at resolve
time. Fields advertised by the schema whose backing REST route is missing in
this snapshot:

| GraphQL field | Backing route | Rust status |
|---|---|---|
| `monitorsDeleteMonitor` | `DELETE /v1/monitors/:id` | missing |
| `monitorsCreateUsageMonitor` | `POST /v1/monitors/usage` | missing |
| `monitorsUpdateUsageMonitor` | `PUT /v1/monitors/usage/:id` | missing |
| `sitesListTemplates` | `GET /v1/sites/templates` | missing |
| `sitesGetTemplate` | `GET /v1/sites/templates/:id` | missing |
| `sitesCreateTemplateDeployment` | `POST /v1/sites/:id/deployments/template` | missing |
| `sitesCreateVcsDeployment` | `POST /v1/sites/:id/deployments/vcs` | missing |
| `functionsListTemplates` | `GET /v1/functions/templates` | missing |
| `functionsGetTemplate` | `GET /v1/functions/templates/:id` | missing |
| `functionsCreateTemplateDeployment` | `POST /v1/functions/:id/deployments/template` | missing |
| `functionsCreateVcsDeployment` | `POST /v1/functions/:id/deployments/vcs` | missing |
| `projectUpdateSMTP` | `PATCH /v1/project/smtp` | missing |
| `projectCreateSMTPTest` | `POST /v1/project/smtp/tests` | missing |
| `projectUpdateLDAP` | `PATCH /v1/project/ldap` | missing |
| `projectCreateLDAPTest` | `POST /v1/project/ldap/tests` | missing |
| `projectListVideoProfiles` | `GET /v1/project/videos/profiles` | missing |
| `projectCreateVideoProfile` | `POST /v1/project/videos/profiles` | missing |
| `projectUpdateVideoProfile` | `PATCH /v1/project/videos/profiles/:id` | missing |
| `projectDeleteVideoProfile` | `DELETE /v1/project/videos/profiles/:id` | missing |
| `usersUpdateUserMFA` | `PATCH /v1/users/:id/mfa` | missing |
| `usersDeleteUserMFAAuthenticator` | `DELETE /v1/users/:id/mfa/authenticators/:type` | missing |
| `vcsUpdateExternalDeployments` | `PATCH /v1/vcs/.../repositories/:id` | missing |

The per-type monitor fields (`monitorsCreateHttpMonitor`, etc.) are not in the
PHP metadata, so they are not in the schema either — the hand-written Console
client is the only definition of those paths.

## Top 20 gaps ranked by Console usage

Counts are unique Console call sites. The table is split in two because the
first group is actionable in this repository and the second cannot be
implemented from its PHP reference.

### Actionable gaps (in-scope)

| # | Gap | Sites | Class | Console caller(s) | Rust owner |
|---:|---|---:|---|---|---|
| 1 | Monitor create/update/delete | 12 | missing | `lib/react-query/hooks/monitors.ts:210-312` | `alerts.rs` |
| 2 | Project video profiles (list/create/update/delete) | 7 | missing | `lib/react-query/hooks/videos.ts:225,781,782,822` | `project.rs` / `project/videos.rs` |
| 3 | Sites templates + template/VCS deployments | 7 | missing | `lib/react-query/hooks/sites.ts:1133,1158,1543,1588` | `project/compute.rs`, `uploads.rs` |
| 4 | Functions templates + template/VCS deployments | 7 | missing | `lib/react-query/hooks/functions.ts:310,462` + create views | `project/compute.rs`, `uploads.rs` |
| 5 | Project SMTP update + test | 4 | missing | `lib/react-query/hooks/smtp.ts:28,53` | `project.rs` / `project/smtp.rs` |
| 6 | Project LDAP update + test | 4 | missing | `lib/react-query/hooks/ldap.ts:73,84` | `project.rs` / `project/ldap.rs` |
| 7 | Users MFA update/delete | 2 | missing | `lib/react-query/hooks/users.ts:906,922` | `account/users.rs` |
| 8 | VCS external deployments | 1 | missing | `lib/react-query/hooks/vcs.ts:609` | `vcs.rs` |

### Frontend-only surface (no reference route in this repo)

| # | Gap | Sites | Class | Console caller(s) | Rust owner |
|---:|---|---:|---|---|---|
| 9 | Domains + DNS | 107 | frontend-only | `lib/react-query/hooks/domains.ts`, pages under `domains/` | none (Cloud control plane) |
| 10 | Organization billing/invoices/add-ons | 86 | frontend-only | `lib/react-query/hooks/organizations.ts`, `addons.ts` | none (Cloud control plane) |
| 11 | AI agent service | 67 | frontend-only | `lib/appwrite/agent/service.ts`, `lib/react-query/hooks/assistant.ts` | none (Cloud control plane) |
| 12 | App distribution | 59 | frontend-only | `lib/react-query/hooks/apps.ts`, `distribution.ts` | none (Cloud control plane) |
| 13 | Dedicated SQL databases (PostgreSQL/MySQL) | 56 | frontend-only | `lib/react-query/hooks/postgres-databases.ts`, `dedicated-databases-*.ts` | none (Cloud control plane) |
| 14 | Product analytics | 23 | frontend-only | `lib/react-query/hooks/analytics.ts` | none (Cloud control plane) |
| 15 | Dedicated DB backups | 16 | frontend-only | `lib/react-query/hooks/dedicated-database-backups.ts` | none (Cloud control plane) |
| 16 | Console regions/plans/index suggestions | 8 | frontend-only | `lib/react-query/hooks/regions.ts:21`, `organizations.ts:781`, `IndexesSpreadsheet.tsx:332`, `Spreadsheet.tsx:6342`, `databases.ts:991`, `education/program.ts:64` | `console.rs` (no reference route) |
| 17 | TablesDB dedicated-DB migrations | 4 | frontend-only | `lib/react-query/hooks/databases.ts:1610,1642,1753` | `migrations.rs` (no reference route) |
| 18 | Projects status + console access | 3 | frontend-only | `lib/react-query/hooks/projects.ts:980`, `lib/appwrite/console-access.ts:44` | `project/directory.rs` (no reference route) |
| 19 | Sites analytics toggle | 2 | frontend-only | `lib/react-query/hooks/sites.ts:1362` | `project/compute.rs` (no reference route) |
| 20 | Project OAuth2 server config | 1 | frontend-only | `.../auth/oauth2-server/settings/View.tsx:671` | `project/oauth2.rs` (no reference route) |

## Notes

- **Monitors:** the Console's `monitors.delete` is two call sites but the entire
  Monitor settings UI depends on create/update; treat row 1 as one unit.
- **Usage:** the `usage` routes are now served, but the metric catalog is large
  and a metric with no local source returns an empty series rather than a 501
  (`usage.rs` header). Dashboard charts that relied on ClickHouse-only metrics
  will render empty.
- **Avatars:** routes are served. `avatars/photo.rs` uses `access::require`
  (`Scope::Account`/`TeamsRead`), so requests in SDK admin mode are rejected at
  `access.rs:330`. The Console calls project-scoped photos through
  `sdk.forProject(...)` (`components/global/shared/Avatar.tsx:71,338`); verify
  this against a running worker before calling the family fully done.
- **Records:** `Query.select` is supported for records; `regex`, joins,
  aggregates and vector similarity are not (`database_queries.rs:796+`).
- **Worker tree in flux:** `project/directory.rs` declared `mod templates;`
  while `project/directory/templates.rs` was absent at snapshot time; the crate
  may not build from this exact tree. Re-run the checks after it settles.
- **Counts** are static call-site counts. A helper imported by 158 files (for
  example `lib/usage/*`) has far more runtime reach than its two direct SDK
  calls suggest.

## Re-check

```sh
# Console API surface
grep -rn "sdk\.forProject\|sdk\.forConsole\|sdk\.forGrowth\|client\.call(" apps/console/src --include='*.ts' --include='*.tsx'

# Worker dispatch
sed -n '120,290p' crates/fullboard/worker/src/lib.rs

# Snapshot used by this report
git rev-parse HEAD
find crates/fullboard/worker/src -name '*.rs' -print0 | sort -z | xargs -0 cat | sha256sum
```