# Console → Rust Worker API coverage

Read-only audit of the calls made by `apps/console` against the routes served by
`crates/fullboard/worker`.

- **Snapshot:** refreshed 2026-11-24T23:34Z at `HEAD 2c71ca4376`. The original call-site
  enumeration was taken at 2026-11-24T21:16Z; the refresh rechecked every previously missing
  route family against the current worker route tables. The worker tree is still being
  modified, so re-run the commands at the end before treating a line number as stable.
- **Not run:** Bun is not installed (`bun: not installed`); the Console was not built or
  executed. This is static source analysis, not runtime verification.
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

The 21:16Z call-site counts (1,565 sites / 706 `service.method` pairs) are retained; this
refresh changes the **served/missing classification**, not the enumeration. All 44 call
sites that were missing at 21:16Z mapped to route arms that now exist.

Status values:

- **Full** — every route the Console calls is dispatched and handled by the worker. A
  behavioural caveat can still apply; it is stated in the note.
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
| project | 95 | 57 | 94 | 0 | 1 | **Full route coverage** — SMTP/LDAP tests return 501 |
| storage | 89 | 13 | 89 | 0 | 0 | Full |
| sites | 88 | 27 | 86 | 0 | 2 | **Full route coverage** — connected-repo template deploy 501 |
| functions | 77 | 27 | 77 | 0 | 0 | **Full route coverage** — connected-repo template deploy 501 |
| tablesDB | 70 | 60 | 66 | 0 | 4 | Full (in-scope); dedicated-DB migrations are Cloud-only |
| videos | 57 | 24 | 57 | 0 | 0 | Full |
| teams | 56 | 11 | 56 | 0 | 0 | Full |
| messaging | 54 | 36 | 54 | 0 | 0 | Full |
| avatars | 52 | 10 | 52 | 0 | 0 | Full route coverage; project-scoped photo auth implemented |
| users | 37 | 27 | 37 | 0 | 0 | **Full** — admin MFA/passkey routes now served |
| proxy | 27 | 11 | 27 | 0 | 0 | Full |
| projects | 26 | 9 | 5 | 0 | 21 | Stages full; add-ons/status are Cloud-only |
| documentsDB | 25 | 18 | 25 | 0 | 0 | Full |
| vectorsDB | 25 | 19 | 25 | 0 | 0 | Full |
| reviews | 23 | 12 | 23 | 0 | 0 | Full |
| console | 18 | 11 | 10 | 0 | 8 | Resources/scopes/templates full; regions/plans/suggestions Cloud-only |
| migrations | 17 | 12 | 17 | 0 | 0 | Full |
| monitors | 16 | 13 | 16 | 0 | 0 | **Full route coverage** — evaluation is not scheduled |
| vcs | 15 | 11 | 15 | 0 | 0 | **Full** — external deployments PATCH served |
| webhooks | 13 | 6 | 13 | 0 | 0 | Full |
| locale | 12 | 4 | 12 | 0 | 0 | Full |
| usage | 8 | 2 | 8 | 0 | 0 | Full; unsourced metrics return an empty series |
| presences | 6 | 3 | 6 | 0 | 0 | Full |
| notifications | 5 | 2 | 5 | 0 | 0 | Full |
| alerts | 5 | 3 | 5 | 0 | 0 | Full |
| organization | 4 | 3 | 4 | 0 | 0 | Full (projects + transfers) |
| tokens | 3 | 3 | 3 | 0 | 0 | Full |

**Overall totals (all services): 1,011 full, 0 missing, 554 frontend-only —
1,565 call sites, 706 distinct `service.method` pairs. Excluding frontend-only,
100% of Console call sites are served (1,011 / 1,011).**

### Delta from the 21:16Z snapshot

| Gap | Call sites | Previous | Current | Rust owner |
|---|---:|---|---|---|
| Project SMTP/LDAP/video profiles/email templates | 15 | missing | served | `project/{smtp,ldap,videos,templates}.rs` |
| Sites templates + template/VCS deployments | 7 | missing | served | `project/compute/{templates,remote}.rs` |
| Functions templates + template/VCS deployments | 7 | missing | served | `project/compute/{templates,remote}.rs` |
| Users MFA update/delete | 2 | missing | served | `account/users/mfa.rs` |
| Monitors create/update/delete | 12 | missing | served | `alerts.rs` |
| VCS external deployments | 1 | missing | served | `vcs.rs` |
| **Total** | **44** | **44 missing** | **0 missing** | |

The project total of 15 covers the project SMTP, LDAP, video-profile and email-template
families; the earlier section B listed only the first three. All four now have route arms;
the SMTP/LDAP **tests** still return 501 (see below).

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

## Gaps now served (exact list)

All Console paths are relative to `apps/console/src`. The Rust owner is the module that
now dispatches the route; dispatch is in `crates/fullboard/worker/src/lib.rs`.

### A. Monitors — writes (`alerts.rs`)

`crates/fullboard/worker/src/alerts.rs` now serves the reads **and** the writes. The
12 Console call sites are served:

| Route | Console caller | Rust owner |
|---|---|---|
| `DELETE /v1/monitors/:monitorId` | `lib/react-query/hooks/monitors.ts:312` | `alerts.rs` |
| `POST /v1/monitors/usage` | `lib/react-query/hooks/monitors.ts:210` | `alerts.rs` |
| `PUT /v1/monitors/usage/:monitorId` | `lib/react-query/hooks/monitors.ts:267` | `alerts.rs` |
| `POST /v1/monitors/http` | `lib/react-query/hooks/monitors.ts:216` | `alerts.rs` |
| `POST /v1/monitors/dns` | `lib/react-query/hooks/monitors.ts:220` | `alerts.rs` |
| `POST /v1/monitors/tcp` | `lib/react-query/hooks/monitors.ts:224` | `alerts.rs` |
| `POST /v1/monitors/smtp` | `lib/react-query/hooks/monitors.ts:228` | `alerts.rs` |
| `PUT /v1/monitors/http/:monitorId` | `lib/react-query/hooks/monitors.ts:260` | `alerts.rs` |
| `PUT /v1/monitors/dns/:monitorId` | `lib/react-query/hooks/monitors.ts:262` | `alerts.rs` |
| `PUT /v1/monitors/tcp/:monitorId` | `lib/react-query/hooks/monitors.ts:264` | `alerts.rs` |
| `PUT /v1/monitors/smtp/:monitorId` | `lib/react-query/hooks/monitors.ts:266` | `alerts.rs` |

`/monitors/{http,dns,tcp,smtp}` still have no PHP route in this repo: only
`POST /v1/monitors/usage` and `PUT /v1/monitors/usage/:monitorId` exist in
`src/Appwrite/Platform/Modules/Alerts/Http/Monitors/`. The per-type paths come
from the Console's hand-written Monitors client
(`lib/appwrite/monitors/service.ts`); the worker now accepts them. This is a
Cloud-contract extension, not a reference route. **Behavioural caveat:** the monitor
evaluator exists in `alerts.rs`, but no Cron call site invokes it, so monitors are not
evaluated on a schedule.

### B. Project settings — SMTP, LDAP, video profiles, email templates

`crates/fullboard/worker/src/project.rs` dispatches the project settings families. The
Console's 15 call sites are served:

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/project/smtp` | `lib/react-query/hooks/smtp.ts:28` | `project/smtp.rs` |
| `POST /v1/project/smtp/tests` | `lib/react-query/hooks/smtp.ts:53` | `project/smtp.rs` (returns 501) |
| `PATCH /v1/project/ldap` | `lib/react-query/hooks/ldap.ts:73` | `project/ldap.rs` |
| `POST /v1/project/ldap/tests` | `lib/react-query/hooks/ldap.ts:84` | `project/ldap.rs` (returns 501) |
| `GET /v1/project/videos/profiles` | `lib/react-query/hooks/videos.ts:225` | `project/videos.rs` |
| `POST /v1/project/videos/profiles` | `lib/react-query/hooks/videos.ts:782,802` | `project/videos.rs` |
| `PATCH /v1/project/videos/profiles/:profileId` | `lib/react-query/hooks/videos.ts:781` | `project/videos.rs` |
| `DELETE /v1/project/videos/profiles/:profileId` | `lib/react-query/hooks/videos.ts:822` | `project/videos.rs` |
| `GET /v1/project/templates/email/:templateId` | `lib/react-query/hooks/email.ts:36` | `project/templates.rs` |
| `GET /v1/project/templates/email/:templateId` (console default) | `lib/react-query/hooks/email.ts:49` | `project/templates.rs` / `console` project |
| `PATCH /v1/project/templates/email/:templateId` | `lib/react-query/hooks/email.ts:65,131` | `project/templates.rs` |

Reference routes exist in
`src/Appwrite/Platform/Modules/Project/Http/Project/SMTP/`,
`.../LDAP/`, `.../Videos/Profiles/` and `.../Templates/Email/`.

### C. Sites and Functions — templates and deployment sources

`crates/fullboard/worker/src/project/compute.rs` now routes the template catalog and the
template/VCS deployment creates:

| Route | Console caller | Rust owner |
|---|---|---|
| `GET /v1/sites/templates` | `lib/react-query/hooks/sites.ts:1133` | `project/compute/templates.rs` |
| `GET /v1/sites/templates/:templateId` | `lib/react-query/hooks/sites.ts:1158` | `project/compute/templates.rs` |
| `POST /v1/sites/:siteId/deployments/template` | `lib/react-query/hooks/sites.ts:1588` | `project/compute/remote.rs` |
| `POST /v1/sites/:siteId/deployments/vcs` | `lib/react-query/hooks/sites.ts:1543` | `project/compute/remote.rs` |
| `GET /v1/functions/templates` | `lib/react-query/hooks/functions.ts:310` | `project/compute/templates.rs` |
| `GET /v1/functions/templates/:templateId` | `lib/react-query/hooks/functions.ts:462` | `project/compute/templates.rs` |
| `POST /v1/functions/:functionId/deployments/template` | `components/pages/projects/$projectId/functions/create/TemplateConfigView.tsx:356` | `project/compute/remote.rs` |
| `POST /v1/functions/:functionId/deployments/vcs` | `components/pages/projects/$projectId/functions/create/RepositoryConfigView.tsx:310` | `project/compute/remote.rs` |

Template catalog reference:
`src/Appwrite/Platform/Modules/Functions/Http/Templates/` and
`.../Sites/Http/Templates/`. The catalog is baked from `project/compute/templates.json`.
**Behavioural caveat:** a template deployment into a connected repository returns 501
because the open-runtimes jobs service is unavailable.

### D. Users — MFA write routes

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/users/:userId/mfa` | `lib/react-query/hooks/users.ts:906` | `account/users/mfa.rs` |
| `DELETE /v1/users/:userId/mfa/authenticators/:type` | `lib/react-query/hooks/users.ts:922` | `account/users/mfa.rs` |

`GET /v1/users/:userId/mfa/factors` already works (`account/mfa/factors.rs`).
Reference: `src/Appwrite/Platform/Modules/Users/Http/Users/MFA/`. **Behavioural caveat:**
authenticator deletion currently accepts only `totp`.

### E. VCS — external deployments

| Route | Console caller | Rust owner |
|---|---|---|
| `PATCH /v1/vcs/github/installations/:installationId/repositories/:repositoryId` | `lib/react-query/hooks/vcs.ts:609` | `vcs.rs` (`Method::Patch` arm) |

All other Console VCS calls (installations, namespaces, repositories, branches, contents,
detection, create/delete) are served.

## Remaining behavioural gaps

These routes are dispatched but do not yet deliver the full reference behaviour. They do
not change the route-level "Full" status, but they are the reasons a Console screen can
still fail or degrade.

| Area | Gap | Worker code | Console impact |
|---|---|---|---|
| Project | SMTP test returns 501; project SMTP settings are not used by the mailer | `project/smtp.rs` | "Send test email" fails; custom SMTP does not change transactional mail |
| Project | LDAP test returns 501; LDAP authentication is a stub | `project/ldap.rs` | "Test connection" fails; directory sign-in is unavailable |
| Project | Video profiles CRUD works, but there is no transcoder | `project/videos.rs`, `videos.rs` | Encoding profiles can be managed; renditions stay pending |
| Monitors | Reads/writes work, but no scheduled evaluation calls `alerts::evaluate` | `alerts.rs` | Monitor settings save; probes do not run on a schedule |
| Compute | Template into a connected repository returns 501 | `project/compute/remote.rs` | "Deploy from template" fails for a repo-connected resource |
| Compute | Deployment retention and screenshot capture are absent | no retention/screenshot service | Old deployments accumulate; screenshots do not refresh |
| VCS | Deployment is created, but the native jobs event is a signed no-op | `project/compute/jobs.rs` | Git push does not apply a remote build result |
| Users | MFA authenticator delete accepts only TOTP | `account/users/mfa.rs` | Admin cannot remove an email or phone factor |
| Records | `Query.regex` is rejected (`database_queries.rs` returns `Unsupported` → 501) | `database_queries.rs` | Table-filter "regex" operator (`lib/table-filters/operators.ts:327`) returns 501 |
| Records | `join`/`innerJoin` and `count`/`sum`/`avg`/`min`/`max` with `groupBy` are compiled; left/outer joins, joined projection and aggregate-with-relation shapes return 501 | `database_queries.rs` | Join/aggregate filters work for the compiled shapes; the unsupported shapes 501 |
| Records | `search` needs a fulltext index; search over a transaction view is 501 | `records.rs` ~L359 | Search screens degrade where no fulltext index is declared |
| Vectors | Cosine/euclidean similarity ordering works; a vector query combined with joins or shaped results returns 501 | `records.rs`, `database_queries.rs` | The core similarity screen works; combined vector/join shapes 501 |
| Storage | `zstd` compression and antivirus scanning return 501 | `storage/files/upload.rs` | Buckets set to zstd/antivirus reject uploads |
| Usage | A metric with no local source returns an empty series rather than a 501 | `usage.rs` | Dashboard charts that relied on ClickHouse-only metrics render empty |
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
time. The fields that were 404 at the previous snapshot now have backing REST
routes:

| GraphQL field | Backing route | Current status |
|---|---|---|
| `monitorsDeleteMonitor` | `DELETE /v1/monitors/:id` | served |
| `monitorsCreateUsageMonitor` | `POST /v1/monitors/usage` | served |
| `monitorsUpdateUsageMonitor` | `PUT /v1/monitors/usage/:id` | served |
| `sitesListTemplates` | `GET /v1/sites/templates` | served |
| `sitesGetTemplate` | `GET /v1/sites/templates/:id` | served |
| `sitesCreateTemplateDeployment` | `POST /v1/sites/:id/deployments/template` | served (connected-repo 501) |
| `sitesCreateVcsDeployment` | `POST /v1/sites/:id/deployments/vcs` | served |
| `functionsListTemplates` | `GET /v1/functions/templates` | served |
| `functionsGetTemplate` | `GET /v1/functions/templates/:id` | served |
| `functionsCreateTemplateDeployment` | `POST /v1/functions/:id/deployments/template` | served (connected-repo 501) |
| `functionsCreateVcsDeployment` | `POST /v1/functions/:id/deployments/vcs` | served |
| `projectUpdateSMTP` | `PATCH /v1/project/smtp` | served |
| `projectCreateSMTPTest` | `POST /v1/project/smtp/tests` | served, returns 501 |
| `projectUpdateLDAP` | `PATCH /v1/project/ldap` | served |
| `projectCreateLDAPTest` | `POST /v1/project/ldap/tests` | served, returns 501 |
| `projectListVideoProfiles` | `GET /v1/project/videos/profiles` | served (preview) |
| `projectCreateVideoProfile` | `POST /v1/project/videos/profiles` | served (preview) |
| `projectUpdateVideoProfile` | `PATCH /v1/project/videos/profiles/:id` | served (preview) |
| `projectDeleteVideoProfile` | `DELETE /v1/project/videos/profiles/:id` | served (preview) |
| `usersUpdateUserMFA` | `PATCH /v1/users/:id/mfa` | served |
| `usersDeleteUserMFAAuthenticator` | `DELETE /v1/users/:id/mfa/authenticators/:type` | served |
| `vcsUpdateExternalDeployments` | `PATCH /v1/vcs/.../repositories/:id` | served |

The per-type monitor fields (`monitorsCreateHttpMonitor`, etc.) are not in the PHP
metadata, so they are not in the schema either — the hand-written Console client is the
only definition of those paths.

## Remaining Cloud-only surface ranked by Console usage

All counts are unique Console call sites. These cannot be implemented from this
repository's PHP reference.

| # | Gap | Sites | Class | Console caller(s) |
|---:|---|---:|---|---|
| 1 | Domains + DNS | 107 | frontend-only | `lib/react-query/hooks/domains.ts`, pages under `domains/` |
| 2 | Organization billing/invoices/add-ons | 86 | frontend-only | `lib/react-query/hooks/organizations.ts`, `addons.ts` |
| 3 | AI agent service | 67 | frontend-only | `lib/appwrite/agent/service.ts`, `lib/react-query/hooks/assistant.ts` |
| 4 | App distribution | 59 | frontend-only | `lib/react-query/hooks/apps.ts`, `distribution.ts` |
| 5 | Dedicated SQL databases (PostgreSQL/MySQL) | 56 | frontend-only | `lib/react-query/hooks/postgres-databases.ts`, `dedicated-databases-*.ts` |
| 6 | Product analytics | 23 | frontend-only | `lib/react-query/hooks/analytics.ts` |
| 7 | Dedicated DB backups | 16 | frontend-only | `lib/react-query/hooks/dedicated-database-backups.ts` |
| 8 | Console regions/plans/index suggestions | 8 | frontend-only | `lib/react-query/hooks/regions.ts:21`, `organizations.ts:781`, `IndexesSpreadsheet.tsx:332`, `Spreadsheet.tsx:6342`, `databases.ts:991`, `education/program.ts:64` |
| 9 | TablesDB dedicated-DB migrations | 4 | frontend-only | `lib/react-query/hooks/databases.ts:1610,1642,1753` |
| 10 | Projects status + console access | 3 | frontend-only | `lib/react-query/hooks/projects.ts:980`, `lib/appwrite/console-access.ts:44` |
| 11 | Sites analytics toggle | 2 | frontend-only | `lib/react-query/hooks/sites.ts:1362` |
| 12 | Project OAuth2 server config | 1 | frontend-only | `.../auth/oauth2-server/settings/View.tsx:671` |

## Notes

- **Monitors:** the Console's `monitors.delete` is two call sites but the entire
  Monitor settings UI depends on create/update; treat the 12 sites as one unit. The
  worker accepts the per-type paths, which have no PHP reference.
- **Usage:** the `usage` routes are served, but the metric catalog is large
  and a metric with no local source returns an empty series rather than a 501
  (`usage.rs` header). Dashboard charts that relied on ClickHouse-only metrics
  will render empty.
- **Avatars:** routes are served. `avatars/photo.rs` supports project sessions, project
  API keys and console admin mode (the organization-membership check is the same
  `GRANTED` predicate as the console). `fixtures/avatars-proof.mjs` covers those paths
  but was **not run** in this audit; the previous "project-scoped photo auth" concern is
  source-resolved, pending runtime proof.
- **Records:** `Query.select` is supported for records. `join`/`innerJoin`
  existence filters and `count`/`sum`/`avg`/`min`/`max` with `groupBy` are compiled;
  `regex`, left/outer joins, joined projection, `orderRandom` and `groupByTimeBucket`
  are not; a vector query combined with joins or shaped results returns 501
  (`database_queries.rs`).
- **Worker tree in flux:** files were being edited during this refresh. Re-run the
  checks before using a line number; counts describe the 23:25Z snapshot.
- **Counts** are static call-site counts. A helper imported by 158 files (for
  example `lib/usage/*`) has far more runtime reach than its two direct SDK
  calls suggest.

## Re-check

```sh
# Console API surface
grep -rn "sdk\.forProject\|sdk\.forConsole\|sdk\.forGrowth\|client\.call(" apps/console/src --include='*.ts' --include='*.tsx'

# Every previously missing family must resolve to a route arm
for p in smtp ldap videos/profiles templates/email; do
  printf '%s: ' "$p"; grep -rl -- "$p" crates/fullboard/worker/src/project | wc -l
done
grep -rl -- 'deployments/template\|deployments/vcs\|"templates"' crates/fullboard/worker/src/project/compute* | wc -l
grep -rl -- 'mfa/recovery-codes\|mfa/authenticators' crates/fullboard/worker/src/account/users | wc -l
grep -rl -- 'monitors/' crates/fullboard/worker/src/alerts.rs | wc -l
grep -n 'Method::Patch' crates/fullboard/worker/src/vcs.rs | head

# Worker dispatch
sed -n '120,290p' crates/fullboard/worker/src/lib.rs

# Snapshot used by this report
git rev-parse HEAD
find crates/fullboard/worker/src -name '*.rs' -print0 | sort -z | xargs -0 cat | sha256sum
```