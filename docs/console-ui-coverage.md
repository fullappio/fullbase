# Console UI and route coverage

Read-only audit of the Console frontend routes in `apps/console` against their
reference pages and the Rust Worker API. This covers the 512 route sources that
the migration registry tracks separately from Worker contracts
(`crates/fullboard/migration/src/main.rs:1202-1203`,
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) line 614).

- **Snapshot:** 2026-11-24T22:10Z, `HEAD 9ec63348e2`. Other processes were
  modifying the Worker tree while this audit ran; counts describe this snapshot
  only.
- **Not run:** Bun is not installed (`bun: not installed`) and
  `apps/console/node_modules` is absent, so the Console was not installed,
  built, served or exercised in a browser. This is static source analysis, not
  UI runtime verification.
- **Worker does not host the UI:** it only redirects console paths to
  `_APP_CONSOLE_URL` (`crates/fullboard/worker/src/console/redirects.rs:28-60`);
  the Bun/TanStack bundle is separate. See `docs/deployment.md` runtime gap F20
  and `docs/deployment.md` line 64.
- **API baselines:** [`console-api-coverage.md`](console-api-coverage.md)
  (snapshot 2026-11-24T21:16Z) and [`sdk-api-coverage.md`](sdk-api-coverage.md)
  (snapshot 2026-11-24T21:44Z). The Console report counts 967 / 1,011 call sites
  served (44 missing, 554 frontend-only); the SDK report counts 703 / 745
  published methods served (26 missing, 16 partial, 44 preview-only). Both
  predate the current Worker tree: the previous audit gaps for project
  SMTP/LDAP/video profiles, function/site templates and template/VCS
  deployments, and users MFA are now dispatched (section 4.2). The current
  route-by-route mapping is in [`api-mapping.md`](api-mapping.md).
- **No secrets:** no token, key, cookie or environment value is reproduced.

## 1. Classification

The 512 sources break down by kind as follows:

| Kind | Count | What it is |
|---|---:|---|
| Page route | 457 | Leaf screen rendered by a TanStack route |
| Shell layout | 5 | `__root`, `_auth`, `_marketing`, `_protected`, `_public` |
| SSR API handler | 30 | `_api/**` handlers served by the Console server |
| Content/export handler | 20 | `.md`, `llms`, `robots`, `sitemap`, CLI and sprite handlers |
| **Total** | **512** | |

Status values used below:

| Status | Meaning | All sources | UI sources (462) |
|---|---|---:|---:|
| **wired** | Present, mapped to its page, and its main data/actions call routes the Worker serves (or the route has no API dependency) | 241 | 241 (52.2%) |
| **blocked** | Present, but a primary flow calls a Worker route that is missing in this snapshot | 0 | 0 |
| **cloud-only** | Present, but depends on an Appwrite Cloud control-plane API that has no route in this repository's PHP reference, or is intentionally Cloud-only | 143 | 143 (31.0%) |
| **frontend-only** | Present and served entirely by the Console (marketing, docs, mock/debug screens, local tools) | 77 | 77 (16.7%) |
| **missing** | Route source present but the page is only a placeholder with no implementation | 1 | 1 (0.2%) |
| **local** | Non-UI route handler (SSR API or content export); no Worker API contract | 50 | 0 |
| **Total** | | **512** | **462** |

Grouping the requested `frontend-only` and `cloud-only` classes gives **220
sources (43.0% of all sources, 47.6% of UI sources)**. **No route source is
absent from the fork**: `routeTree.gen.ts` imports all 512 modules and no module
is orphaned. The `missing` count is the `advisor` placeholder, not a missing
file. Two navigation targets have no route at all (`/projects/$projectId/logs`
and `/projects/$projectId/errors`); both are rendered disabled as "soon" and are
outside the 512-source inventory (see section 4.5).

**No UI route in the in-scope Console surface is blocked by a missing Worker
route at this HEAD.** The nine routes this audit initially marked blocked
(matching gaps in the two API audits) were implemented while the audit ran
(commit `9ec63348e2` and preceding working-tree changes). Cloud-only routes
remain on absent control-plane APIs and are counted separately. Section 4.2
keeps the reconciliation so the delta against the published audits is explicit.

## 2. Inventory and reference mapping

### 2.1 Sources by area

| Area | Sources | Wired | Blocked | Cloud-only | Frontend-only | Missing | Local |
|---|---:|---:|---:|---:|---:|---:|---:|
| Shell/layout | 5 | 5 | 0 | 0 | 0 | 0 | 0 |
| Auth | 16 | 11 | 0 | 5 | 0 | 0 | 0 |
| Account (incl. impersonation) | 12 | 7 | 0 | 5 | 0 | 0 | 0 |
| Organization | 48 | 7 | 0 | 41 | 0 | 0 | 0 |
| Project | 282 | 206 | 0 | 74 | 1 | 1 | 0 |
| Agent | 14 | 0 | 0 | 14 | 0 | 0 | 0 |
| Marketing | 43 | 0 | 0 | 1 | 42 | 0 | 0 |
| Docs | 8 | 0 | 0 | 0 | 8 | 0 | 0 |
| Public misc | 33 | 5 | 0 | 3 | 25 | 0 | 0 |
| Scaffold (`_protected`) | 1 | 0 | 0 | 0 | 1 | 0 | 0 |
| SSR API | 30 | 0 | 0 | 0 | 0 | 0 | 30 |
| Content export | 20 | 0 | 0 | 0 | 0 | 0 | 20 |
| **Total** | **512** | **241** | **0** | **143** | **77** | **1** | **50** |

Project routes alone are 282 of 512 sources (55.1%). Organization routes are 48
(9.4%), marketing 43 (8.4%), public misc 33 (6.4%), SSR API 30 (5.9%), content
exports 20 (3.9%), auth 16 (3.1%), agent 14 (2.7%), account 12 (2.3%), docs 8
(1.6%) and the shell 5 (1.0%).

### 2.2 Route tree facts

| Fact | Value | Evidence |
|---|---:|---|
| Route source files | 512 | `apps/console/src/routes/**` |
| Modules imported by the generated tree | 512 | `apps/console/src/routeTree.gen.ts` |
| Imports without a source file | 0 | Generated tree vs `src/routes` |
| Sources not imported by the tree | 0 | Generated tree vs `src/routes` |
| Registered route ids (`createFileRoute`) | 511 | `__root` has no id |
| Files with `loader` | 270 | `grep -l "loader:"` |
| Files with `beforeLoad` | 121 | `grep -l "beforeLoad"` |
| Files with at least one redirect | 166 | `grep -l "throw redirect\\|redirect({"` |
| Files with `validateSearch` | 102 | `grep -l "validateSearch"` |
| Route files rendering `<Outlet>` | 50 | Nested layouts |
| Pathless layouts | 5 | `__root`, `_auth`, `_marketing`, `_protected`, `_public` |
| Files with an explicit `errorComponent` | 2 | `__root`, project layout |
| Files with `notFoundComponent` | 7 | Account, project, apps detail, docs |
| Files with `pendingComponent` | 3 | Table/document row routes |
| Route files using `t()`/`translate()` | 24 | i18n at route level |

`routeTree.gen.ts` is 12,494 lines and is the generated artifact the router
loads; the 512/512 match means the generated tree is in sync with the source
tree at this snapshot.

### 2.3 Reference page and feature mapping

| Route feature | Sources | Reference page/component | Reference API owner |
|---|---:|---|---|
| Shell and routing | 5 | `src/routes/__root.tsx`, `src/router.tsx`, pathless layouts | none |
| Auth and account recovery | 16 | `src/components/pages/auth/*`, `src/components/global/auth/*` | `Modules/Account` |
| Account | 12 | `src/components/pages/account/*` | `Modules/Account`; billing/affiliates Cloud-only |
| Organization | 48 | `src/components/pages/organizations/$orgId/*` | `Modules/Organization`, `Modules/Projects`; billing, domains, apps, marketplace, agent Cloud-only |
| Project overview, onboarding, API keys | 5 | `src/components/pages/projects/$projectId/{overview,onboarding,shared}` | `Modules/Project`, `Modules/Projects` |
| Project Auth (users, teams, providers, policies) | 25 | `src/components/pages/projects/$projectId/auth/*` | `Modules/Users`, `Modules/Teams`, `Modules/Project/Http/Project/{Policies,AuthMethods,Protocols,Sessions,Templates}` |
| Databases (TablesDB, DocumentsDB, VectorsDB) | 45 | `src/components/pages/projects/$projectId/databases/*` | `Modules/Databases` |
| Dedicated PostgreSQL/MySQL | 49 | `.../databases/{postgres,mysql}/*` | Cloud control plane, no PHP reference |
| Functions | 32 | `.../functions/*` | `Modules/Functions`, `Modules/Compute` |
| Sites | 29 | `.../sites/*` | `Modules/Sites`, `Modules/Compute`, `Modules/Proxy` |
| Storage | 6 | `.../storage/*` | `Modules/Storage` |
| Messaging | 16 | `.../messaging/*` | `Modules/Messaging` |
| Realtime | 5 | `.../realtime/*` | Worker `crates/fullboard/worker/src/realtime.rs` |
| Usage | 6 | `.../usage/*` | `Modules/Usage` |
| Monitors and alerts | 3 | `.../monitors/*` | `Modules/Alerts`, worker `alerts.rs` |
| Reviews | 6 | `.../reviews/*` | `Modules/Reviews` |
| Videos | 14 | `.../videos/*`, `player.$videoId` | `Modules/Videos` (preview flag) |
| Project settings and migrations | 13 | `.../settings/*` | `Modules/Project`, `Modules/Webhooks`, `Modules/Migrations`, `Modules/Proxy` |
| Agent | 29 | `src/components/pages/agent/*`, `.../organizations/$orgId/agent/*` | Cloud-only agent service, no PHP module |
| Marketing, generator and affiliate link | 43 | `src/components/pages/{home,marketing,blog,pricing,products,...}` | none |
| Docs | 8 | `src/components/pages/docs/*`, `src/content/docs/*` | none |
| SSR API | 30 | `apps/console/server.ts`, `src/routes/_api/*` | Console server only |
| Content exports | 20 | SEO/prerender and CLI handlers | Console server only |

The project settings count in this table (13) covers the 8 wired project
settings routes plus the SMTP, LDAP and custom-domain routes; firewall routes
are counted in their own Cloud-only row.

## 3. Guards, profiles, session and boundaries

### 3.1 Authentication and session requirements

| Layer | Guard or behavior | Evidence |
|---|---|---|
| Root | No auth guard. Runs pre-launch redirect and mounts providers, error boundary and i18n. | `src/routes/__root.tsx` |
| `_public` | `ssr: false`; prefetches account and console variables before child loaders. | `src/routes/_public.tsx` |
| `_auth` | `ssr: false`; refreshes the account on navigation, except on `/mfa`. | `src/routes/_auth.tsx` |
| Account | `RequireAuth` wraps the account View. | `src/routes/_public/account.tsx` |
| Organization | `RequireAuth` + organization/overview prefetch. | `src/routes/_public/organizations.$orgId.tsx:105` |
| Project | `RequireAuth` plus project access resolution, region restore and plan/billing curtains. | `src/routes/_public/projects.$projectId.tsx:867` |
| `_protected` | Loader-only scaffold; the example route does not add `RequireAuth`. Not a production area. | `src/routes/_protected.tsx`, `src/routes/_protected/example-protected-route.tsx` |

`RequireAuth` (`src/components/global/auth/RequireAuth.tsx`) implements the
session contract:

- 401: redirect to `/sign-in` with a validated relative `redirect` (750 ms
  duplicate-redirect guard).
- 403: render `AccountAccessBlockedScreen`, not a sign-in redirect.
- MFA pending (`user_more_factors_required`): redirect to `/mfa`.
- Unverified console email: redirect to `/verify-email` (Cloud profile only,
  `requiresConsoleEmailVerification`).
- Sign-out hard-navigates to `/sign-in`.

Optional-auth pages are listed in `isOptionalAuthPage`
(`RequireAuth.tsx:49-88`): `/oauth2/consent`, `/auth/oauth2/*`,
`/auth/alerts/unsubscribe`, `/transfer`, `/init`, `/education/join`,
`/agent*` and `/assistant*` only when the agent feature is on, `/debug/*`,
`/player*`, and the marketing page paths. Auth pages
(`/sign-in`, `/sign-up`, `/recovery`, `/reset`, `/join`, `/mfa`,
`/verify-email`, `/auth/magic-url`) never redirect a guest to sign-in.

The root page (`src/routes/_marketing/index.tsx`) is the only route that decides
between the marketing home and the console: guests see the marketing page,
signed-in users redirect to their default organization, and unverified/blocked
accounts are sent to verification or the blocked screen. Pre-launch mode
(`VITE_CONSOLE_PRE_LAUNCH`) sends every non-`/init` path to `/init`
(`src/routes/__root.tsx:207-212`).

### 3.2 Console profile gating

`VITE_CONSOLE_PROFILE` defaults to `cloud`; when unset, the profile is inferred
from the endpoint (`src/lib/console-profiles.ts`, `getProfileFromEnv` and
`detectProfileFromEndpoint`). The debug menu can override the profile in
localStorage. Features that gate routes:

| Feature | Cloud | Self-hosted | Routes affected |
|---|---:|---:|---|
| `billing` | on | off | Account billing, organization billing/support, `/upgrade`, project billing curtains |
| `usageStats` | on | on | Usage, monitors chart, database/function/site usage |
| `activity` | on | off | Project, user and team activity routes |
| `marketing` | on | off | 43 marketing routes and 8 docs routes |
| `multiTenancy` | on | off | Organization/project switching surfaces |
| `orgRoles` | on | off | 39 route loaders using `console-rbac-loader`; self-hosted is full access |
| `accountMfa`, `accountIdentities`, `accountOAuth`, `accountPasskeys`, `accountApplications` | on | off | Account security/applications and auth methods |
| `compliance` | on | off | Organization compliance settings |
| `agent` | off | off | 29 agent routes; debug override only |
| `notifications`, `browserAlerts` | off | off | Account notifications and build alerts |
| `databaseBackups`, `databasePitrRestore`, `databaseSpecifications` | on/off/on | off | Database backups, PITR, specification tabs |
| `nativeDbsMongo` | off | off | MongoDB product surface |
| `videos` | off | off | 14 video routes; preview experiment |
| `reviews` | off | off | 6 review routes; internal preview |
| `alerts` | off | off | 3 monitors routes; usage monitors experiment |
| `analytics` | off | off | 5 product analytics routes |
| `projectEnvironments` | off | off | Environment switcher/create route |
| `affiliates` | on | off | Account affiliates |
| `init` | on | off | Init marketing pages |
| `orgApiKeys` | off | off | Organization partners/API keys |
| `partnersDocs` | off | off | `/docs/partners` |
| `userVerification`, `cookieBanner`, `systemStatus` | on | off | Auth/consent/status surfaces |
| `blogDrafts` | off | off | Draft blog posts |

There are two distinct gates:

1. **Feature-table gates** use `getActiveProfileFeatures()` or
   `useConsoleProfile()`. 61 route files check a feature or profile directly;
   251 component/lib files do the same.
2. **Cloud-only gates** use `isCloudProfile()` directly. They cover
   organization custom domains, firewall, organization apps/marketplace,
   organization OAuth apps, dedicated PostgreSQL/MySQL, and are independent of
   the feature table.

**Unguarded Cloud-only route groups (4 routes).** These are reachable on a
self-hosted profile and call a Cloud API that has no route in this repository:

| Route group | Sources | Why it fails on self-hosted |
|---|---:|---|
| `/projects/$projectId/stores` | 3 | No cloud gate; calls the `apps` distribution service; sidebar marks it "soon" but the route is directly addressable |
| `/domains/continue` | 1 | Domain purchase continuation; no cloud gate, calls domain/billing control-plane routes |

Project custom domains are not in this table: the page reads project proxy
rules (`project-domains.ts` uses `sdk.forProject().proxy.listRules`), which the
Worker serves. Only its organization-domain section uses the Cloud `domains`
service, and the loader catches that failure. All other Cloud-only groups have
a profile or feature guard: organization
domains/apps/marketplace (`isCloudProfile`), billing/compliance (`billing`),
dedicated databases (`isCloudProfile` in the database layout), analytics
(`analytics`), activity (`activity`), firewall (`isCloudProfile`), backups/PITR/
specifications (feature + profile), agent (feature + debug), and project OAuth2
server (`isCloudProfile()` inside `canShowProjectOAuth2Server`,
`src/lib/console-access-checks.ts:309-314`, called from each route loader).

Self-hosted navigation is additionally filtered in two places:

- `SelfHostedRouteRedirect` (`src/components/global/auth/SelfHostedRouteRedirect.tsx`)
  sends every path outside `isSelfHostedAllowedPath` to `/sign-in`; the allowed
  set is `/`, console auth paths, console areas, `/debug/*`, `/reset` and
  `/player*` (`src/lib/self-hosted-route-access.ts`).
- `_marketing` and `docs` call `redirectIfMarketingDisabled` in `beforeLoad`
  (`src/lib/marketing/marketing-route-guard.ts`), which redirects to `/` when
  `features.marketing` is off. A boot script covers the localStorage override
  before hydration.

### 3.3 Role-based access

39 route files import `console-rbac-loader` and call a `canAccess*` helper
before rendering settings, security, variables or organization administration.
Self-hosted has `orgRoles: false`, so `FULL_ACCESS` is returned and those guards
do not restrict. The guarded route families are project settings, auth
policies/settings/templates/social providers, database/table settings and
security, bucket/function/site/topic settings, organization settings and
domains, and video settings. RBAC redirects use `throw redirect(...)` in the
loader so unauthorized users never mount the page.

### 3.4 Redirects and legacy URLs

166 route files contain at least one redirect. The main behaviors are:

| Redirect | Source | Target |
|---|---|---|
| Root guest/signed-in decision | `_marketing/index.tsx` | marketing home, `/organizations/$orgId`, `/verify-email`, `/account`, `/sign-in` |
| Pre-launch lock | `__root.tsx` | `/init` |
| Auth failure | `RequireAuth.tsx` | `/sign-in`, `/mfa`, `/verify-email` |
| Marketing disabled | `_marketing.tsx`, `docs.tsx` | `/` |
| Self-hosted non-console path | `SelfHostedRouteRedirect.tsx` | `/sign-in` |
| Project access error | `projects.$projectId.tsx` | `/projects/$projectId` or error view |
| Feature-off route | 61 route files | project overview, account, `/`, parent route |
| Legacy `/app` | `_public/app.tsx` | `/` |
| Legacy database path | `projects.$projectId.databases.$databaseId.tsx` | product-kind database URL |
| Explorer | `projects.$projectId.explorer.tsx` | `/projects/$projectId/playground` |
| Identity servers index | `settings.identity-servers.tsx` | LDAP child |
| Affiliate short link | `i.$linkId.tsx` | `/v1/affiliates/invite/...` |
| Discord | `discord.tsx` | external invite |

The database redirects are particularly dense: `$dbKind` routes redirect table
and collection tabs to tables/rows/columns/indexes/security/settings URLs
through `src/lib/database-route-redirects.ts`.

### 3.5 Layout nesting

- Root mounts theme, i18n, query client, auth, Sentry, realtime-independent
  providers, the right pane, the fullscreen loader and the root error boundary
  (`src/routes/__root.tsx`, `src/router.tsx`).
- `_marketing` and `docs` provide the public site shell; `_marketing` is
  server-rendered for SEO, while `_public` and `_auth` disable SSR.
- `_public` nests account, organizations, projects, agent and the public tools.
- The organization layout chooses between `OrgOverview` (header and tabs) and an
  outlet-only layout for domain detail/wizards, marketplace/app detail, support
  and agent (`src/routes/_public/organizations.$orgId.tsx`).
- The project layout provides the project sidebar/header, environment banner,
  blocked/paused/budget/plan-usage/education/zero curtains, realtime provider,
  session migration provider and the CLI shell
  (`src/routes/_public/projects.$projectId.tsx`).
- Service layouts nest under the project layout: 50 route files render
  `<Outlet>` (databases by kind/table, functions, sites, messaging, storage,
  auth policies, settings sub-tabs, videos, reviews, monitors).
- `_protected` is a one-route scaffold and is not part of the product shell.

### 3.6 Error and not-found boundaries

- Router defaults: `defaultNotFoundComponent: NotFound` and
  `defaultErrorComponent: ErrorComponent`
  (`src/router.tsx`), plus `defaultOnCatch` for stale-chunk recovery and Sentry.
- Root `errorComponent` and project layout `errorComponent` are the only
  route-level error components. The root also mounts `RootShellCatchBoundary`.
- `NotFound` builds the correct console, marketing or docs shell for the path
  (`src/components/error/NotFound.tsx`); `ErrorComponent` handles offline,
  stale chunk, access and generic failures and is translated through `useT`.
- 7 routes define `notFoundComponent`: account, project layout, app detail,
  docs layout and the three docs reference routes.
- 14 routes call `notFound()` (11 marketing, 3 docs) for missing blog posts,
  changelog entries, integrations, authors, threads, products, init tickets or
  reference pages.
- 3 table/document routes set `pendingComponent` (`tables/$tableId/rows`,
  `tables/$tableId/documents`, `collections/$collectionId/documents`). This is
  the only pending UI in the route tree; the rest rely on the fullscreen loader
  or keep the previous page mounted.
- Most console detail views handle an entity 404 inside the view rather than a
  route boundary; unmatched URLs fall back to the router-level `NotFound`.

### 3.7 Translated strings

- Languages: English source plus Hebrew (`he`) and Japanese (`ja`) dictionaries
  under `src/lib/i18n/dictionaries/`; the shell catalog is
  `src/lib/i18n/messages/{en,he,ja}.ts`.
- `I18nProvider` is mounted at the root (`src/routes/__root.tsx:699`);
  `useT()`/`translate()` are the standard APIs.
- 1,133 of 1,515 page components (74.8%) use `useT()` or `translate()`. 24 route
  files use translation directly; the rest translate inside page components.
- **Document titles are not translated.** `pageTitle()` concatenates the English
  parts with ` · Appwrite` (`src/lib/utils/page-title.ts`); 269 route head calls
  use it. Route-level meta titles and SEO copy stay English.
- Debug menu and debug panels are English-only by design. Blog, changelog, docs
  and legal bodies are content, not translated UI. Marketing shell copy uses the
  i18n catalog.
- Language quality gates exist as `bun run i18n:audit:he` and
  `bun run i18n:audit:ja` (`scripts/i18n-audit-*.ts`), but they were not run
  because Bun is absent.

## 4. Status detail

### 4.1 Wired routes (241)

The wired set includes all five shells and the main console product surfaces:

- Account layout/index/security/sessions/notifications and impersonation.
- Organization overview/members/settings members/danger zone/partners (partners
  is wired but its `orgApiKeys` flag is off by default).
- Project overview, onboarding, API keys, playground/explorer, apps/platforms,
  realtime, usage, storage, messaging, databases, functions, sites, auth,
  teams, users (including the MFA card), migrations, webhooks, variables, SMTP,
  LDAP, custom domains (project proxy rules), function/site templates and
  template/VCS deployments, and video profiles.
- Auth flows and account recovery, plus public tools: transfer claim, preview
  auth, VCS contributor authorization, video player.

Some wired routes are feature-gated off by default. They are wired because the
Worker serves their routes, not because they are reachable in a default
deployment:

| Surface | Routes | Default flag |
|---|---:|---|
| Monitors and alerts | 3 | `alerts: false` in both profiles |
| Reviews | 6 | `reviews: false` in both profiles |
| Videos | 14 | `videos: false` in both profiles |
| Organization partners | 1 | `orgApiKeys: false` in both profiles |
| Account notifications | 1 | `browserAlerts: false` in both profiles |

Wired routes with documented partial API behavior (the route exists and loads,
but a documented operation degrades):

| Surface | Routes affected | Partial behavior |
|---|---|---|
| Databases (TablesDB/DocumentsDB/VectorsDB) | 45 | `Query.regex`, `orderRandom`, joins and aggregates return 501; search needs a fulltext index (`docs/sdk-api-coverage.md`) |
| Vectors similarity | inside the database routes | Similarity search and vector ordering are not ported |
| Storage | 6 | Buckets set to `zstd` or antivirus reject uploads with 501 |
| Usage | 6 | Metrics without a local source return an empty series instead of an error |
| Avatars | shared components | Project-scoped photo calls can be rejected by `access::require`; verify on a running Worker |
| Sites/functions deployment | deployments tabs | Activation/duplicate/download/status routes exist; residual build-artifact parity remains |

### 4.2 Blocked routes (0 at this HEAD)

`console-api-coverage.md` (sections B-D) and `sdk-api-coverage.md` (normal rows
1-14 and the preview-only video-profile note) list nine routes as blocked. All
nine families are dispatched in the current tree, and `docs/api-mapping.md`
marks them implemented. The Console needs no change; only runtime and
behavioral proofs remain.

| Route | Previously missing route | Current Worker handler | Remaining caveat |
|---|---|---|---|
| `/projects/$projectId/settings/smtp` | `PATCH /v1/project/smtp`, `POST /v1/project/smtp/tests` | `crates/fullboard/worker/src/project/smtp.rs` via `project.rs:149-151` | The test route contacts a real SMTP server; runtime proof outstanding |
| `/projects/$projectId/settings/identity-servers/ldap` | `PATCH /v1/project/ldap`, `POST /v1/project/ldap/tests` | `project/ldap.rs` via `project.rs:152-154` | Same, LDAP server required for the test |
| `/projects/$projectId/functions/templates` | `GET /v1/functions/templates`, `GET /v1/functions/templates/:templateId` | `project/compute/templates.rs` via `compute.rs:63-74` | Catalog is baked from `templates.json`; behavioral proof outstanding |
| `/projects/$projectId/functions/create/template/$templateId` | `GET /v1/functions/templates/:templateId`, `POST /v1/functions/:functionId/deployments/template` | `compute/templates.rs`, `compute/remote.rs::template` | A connected repository returns 501 because the open-runtimes jobs service is unavailable |
| `/projects/$projectId/functions/create/repository/$repository` | `POST /v1/functions/:functionId/deployments/vcs` | `compute/remote.rs::vcs` | The build result is not applied: a signed jobs event is acknowledged with 204 only (`docs/api-mapping.md`) |
| `/projects/$projectId/sites/create/templates/$template` | `GET /v1/sites/templates/:templateId`, `POST /v1/sites/:siteId/deployments/template` | `compute/templates.rs`, `compute/remote.rs::template` | Same connected-repository 501 |
| `/projects/$projectId/sites/create/repositories/$installationId/$repositoryId` | `POST /v1/sites/:siteId/deployments/vcs` | `compute/remote.rs::vcs` | Same jobs/build-result caveat |
| `/projects/$projectId/auth/users/$userId` | `PATCH /v1/users/:userId/mfa`, `DELETE /v1/users/:userId/mfa/authenticators/:type` | `account/users/mfa.rs` via `account/users.rs` | Delete accepts `totp` only; email/phone authenticators cannot be removed from this route |
| `/projects/$projectId/videos/profiles` | project video-profile list/create/update/delete (preview-only) | `project/videos.rs` via `project.rs:155-157` | `videos` feature flag is off in both profiles, so the screen is hidden by default |

The behavioral gaps in the last column do not remove the routes. They are
tracked in `docs/api-mapping.md` as partial behavior, not missing dispatch.

### 4.3 Cloud-only routes (143)

| Group | Sources | Gate | Notes |
|---|---:|---|---|
| Dedicated PostgreSQL/MySQL (`databases/{postgres,mysql}/*`) | 49 | `isCloudProfile()` in the database layout | No PHP reference for the dedicated engines |
| Agent (`/agent*`, `/organizations/$orgId/agent/*`, MCP callbacks) | 29 | `features.agent` (off) + debug/RBAC | Cloud-only agent service |
| Organization apps/distribution | 11 | `isCloudProfile()` | `apps` service, no PHP reference |
| Organization domains | 9 | `isCloudProfile()` (8 org routes) | Top-level `/domains/continue` is **not** gated |
| Organization billing/compliance/support | 6 | `features.billing` / `compliance` | Cloud billing |
| Account billing/affiliates/applications | 5 | `billing` / `affiliates` / `accountApplications` | Cloud billing and OAuth2 consents |
| Project analytics | 5 | `features.analytics` (off) | Cloud analytics service |
| Database backups/replication/specification | 5 | `databaseBackups` / `databaseSpecifications` | Feature and profile gated |
| Organization marketplace | 4 | `isCloudProfile()` | Cloud marketplace |
| Project firewall | 4 | `isCloudProfile()` | Cloud WAF |
| Project OAuth2 server | 3 | `isCloudProfile()` inside `canShowProjectOAuth2Server` | No PHP reference for provider-server apps; the index, apps and legacy settings routes all call the RBAC helper |
| Project distribution (`stores`) | 3 | **no cloud gate**, sidebar "soon" | `apps` distribution absent |
| Auth OAuth2 consent/device | 2 | optional auth | OAuth2 provider-server endpoints |
| Upgrade | 1 | `features.billing` | Cloud billing flow |
| Education join | 1 | feature/flow | Education program API |
| Project activity | 1 | `features.activity` | `activities` service is frontend-only |
| Project agents | 1 | debug + RBAC | Agent service |
| Project environments | 1 | `projectEnvironments` (off) | No environments API |
| User/team activity | 2 | `features.activity` | `activities` service |
| Affiliate short link | 1 | feature/flow | Affiliates API |

The Cloud control-plane services behind these routes are enumerated in
`console-api-coverage.md`: domains (107 call sites), organizations billing (86),
agent (67), apps (59), PostgreSQL/MySQL (56), analytics (23), OAuth2 (21),
WAF (18), backups (16), affiliates (13), manager (12), activities (3). No PHP
route exists for them in this repository, so they cannot be implemented from
this reference.

### 4.4 Frontend-only routes (77)

| Group | Sources | Notes |
|---|---:|---|
| Marketing | 42 | 37 marketing pages plus 5 generator routes; gated by `features.marketing`, no API |
| Debug previews | 19 | Public mock auth/error/impersonation/education screens under `/debug/*`; no API, no auth requirement |
| Docs | 8 | Docs shell, catch-all, references, tutorials and partners; gated with marketing |
| Internal previews | 3 | `/blocks`, `/cache`, `/comps`; local tools, no API |
| Scaffold | 1 | `_protected/example-protected-route` |
| `/app` | 1 | Legacy redirect to `/` |
| `/init` | 1 | Init event surface; feature-gated |
| Project Imagine | 1 | Mock data and external images; no API and no navigation link found |
| Sales | 1 | Local contact-sales wizard; no API, auth-gated |

### 4.5 Missing routes (1 placeholder plus 2 navigation targets)

| Item | Classification | Evidence |
|---|---|---|
| `/projects/$projectId/advisor` | Placeholder page (`ComingSoonView title="Advisor"`), no API, sidebar item disabled | `src/routes/_public/projects.$projectId.advisor.tsx`, `src/components/global/layout/Sidebar.tsx:296-301` |
| `/projects/$projectId/logs` | No route source; sidebar "soon" item is a non-clickable span | `Sidebar.tsx:263` |
| `/projects/$projectId/errors` | No route source; sidebar "soon" item is a non-clickable span | `Sidebar.tsx:282` |

No source file that exists in `apps/console/src/routes` is missing from the
generated tree, and no generated import is missing a source. The two disabled
navigation targets are the only shipped links with no matching route.

### 4.6 Local, non-UI handlers (50)

- 30 `_api/**` handlers: AI/ask, A2A, OG images (cover/init/image), generator
  cover/diagram, blog/changelog RSS, changelog JSON, sitemap/news, schemamap,
  debug IP, hello, references API (model/nav counts/openapi/service), Bird and
  Resend proxy endpoints, and the OpenAPI JSON handler.
- 20 content/export handlers: `.md` exports (`/`, `/auth`, `/blog`,
  `/changelog`, `/alternative-to`, `/integrations`, `/pricing`, `/setup`,
  `/docs`, `/for-agents`), `llms.txt`/`llms-full.txt` aliases, `robots.txt`,
  `sitemap.xml`, CLI install scripts and the icon sprite.

These are served by the Console server/prerender layer, not the Worker. They
have no Worker API contract and are excluded from the UI status counts.

## 5. Top 20 UI and route gaps by user impact

These are the remaining gaps after the nine previously blocked API families
were dispatched. Rows 17-19 are Cloud-only surfaces that are unavailable by
design in a self-hosted deployment; they are listed because they are the
largest remaining parity gap, not because a Worker route is missing.

| # | Gap | Affected routes / components | Class | Evidence and impact |
|---:|---|---|---|---|
| 1 | Distribution/Stores is reachable but calls a Cloud distribution API | 3 routes under `stores` | cloud-only, unguarded | Sidebar marks it "soon" (`Sidebar.tsx:239`) but the route has no guard and calls `apps`/distribution hooks |
| 2 | Domain purchase continuation is reachable on self-hosted | `/domains/continue` | cloud-only, unguarded | No `isCloudProfile()` guard; calls domain checkout control-plane routes |
| 3 | Users passkeys have no admin UI | no route | missing UI | The Worker now serves `/v1/users/:userId/passkeys*`, but no Console screen lists, edits or revokes them (`docs/api-mapping.md` Users section) |
| 4 | Users MFA recovery codes have no admin UI | no route | missing UI | The Worker now serves `/v1/users/:userId/mfa/recovery-codes`, but no Console screen reads or regenerates them |
| 5 | Git/VCS deployments do not apply build results | `functions/$functionId/deployments`, `sites/$siteId/deployments` | wired, behavioral | The deployment is created, but the native build pipeline acknowledges the signed jobs event with 204 and does not apply a remote build result (`docs/api-mapping.md`, Functions partial note) |
| 6 | Template deployment into a connected repository returns 501 | `functions/create/template/$templateId`, `sites/create/templates/$template` | wired, behavioral | `compute/remote.rs::template` returns 501 when `providerRepositoryId` is set because the open-runtimes jobs service is unavailable |
| 7 | Storage settings accept codecs/scanners that reject uploads | 6 storage routes | wired, partial API | `zstd` and antivirus return 501 (`docs/sdk-api-coverage.md` partial routes). Users can configure a bucket that cannot receive files |
| 8 | Database filters expose regex/geo/aggregate operators that return 501 | 45 database table/collection routes | wired, partial API | `Query.regex`, geographic filters, joins and aggregates are unsupported (`database_queries.rs`, `docs/api-mapping.md`) |
| 9 | Vectors similarity search is not usable | vectors database routes | wired, partial API | Similarity search and vector ordering are not ported (`rfc/migration-rust-cloudflare.md`, `docs/api-mapping.md`) |
| 10 | Usage charts render empty for metrics without a local source | 6 usage routes | wired, partial API | `usage.rs` returns an empty series instead of an error; ClickHouse-only metrics look like zero usage |
| 11 | MFA authenticator delete accepts only TOTP | `auth/users/$userId` | wired, behavioral | `account/users/mfa.rs` rejects any type other than `totp`; admins cannot remove an email or phone factor |
| 12 | Project-scoped avatars can be rejected | shared avatar components | wired, partial API | `avatars/photo.rs` uses `access::require` with account/team scopes; Console project SDK calls may 403. Verify on a running Worker (`docs/sdk-api-coverage.md`) |
| 13 | Advisor is a placeholder screen | `advisor` | missing | Renders `ComingSoonView`; sidebar item is disabled. No implementation or API |
| 14 | Imagine is a mock-only, orphaned screen | `imagine` | frontend-only | Uses local mock data and Unsplash images; no route link found in navigation |
| 15 | Planned project logs/errors routes are absent | `/projects/$projectId/logs`, `/projects/$projectId/errors` | missing route target | Sidebar shows disabled "soon" items with no route source (`Sidebar.tsx:263,282`). Low impact because users cannot click them |
| 16 | Debug preview routes are public and unauthenticated | 19 `/debug/*` routes | frontend-only | Mock auth/error/impersonation screens ship in the route tree with no feature gate. They do not call the API, but they are production-reachable |
| 17 | Dedicated PostgreSQL/MySQL is unavailable on self-hosted | 49 routes under `databases/{postgres,mysql}` | cloud-only by design | The routes are correctly gated by `isCloudProfile()`; a self-hosted user has no dedicated database product |
| 18 | Organization apps, marketplace and custom domains are unavailable on self-hosted | 23 routes | cloud-only by design | Correctly gated by `isCloudProfile()`; these are Cloud control-plane products, not portable from this reference |
| 19 | Cloud agent, billing, analytics, activity and WAF are unavailable on self-hosted | 67 routes | cloud-only by design | Feature/profile gated and documented in `console-api-coverage.md`; the Console redirects them on self-hosted rather than failing open |
| 20 | Custom domains tab mixes project proxy rules with Cloud organization domains | 3 routes under `settings/domains` | wired, partial | Project rules use served proxy APIs; the organization-domain list uses the Cloud `domains` service. The loader catches that failure, so self-hosted shows the project tab with an empty or partial organization section |

## 6. Routes that needed only the Worker gaps already listed

At the audit baseline, these routes needed no Console change: implementing the
routes already listed in `console-api-coverage.md` and `sdk-api-coverage.md`
was sufficient. The current Worker dispatches all of them, so the remaining
item is runtime proof, not UI work.

| Route | Previously missing Worker route(s) | Current handler |
|---|---|---|
| `/projects/$projectId/settings/smtp` | `PATCH /v1/project/smtp`; `POST /v1/project/smtp/tests` | `project/smtp.rs` |
| `/projects/$projectId/settings/identity-servers/ldap` | `PATCH /v1/project/ldap`; `POST /v1/project/ldap/tests` | `project/ldap.rs` |
| `/projects/$projectId/functions/templates` | `GET /v1/functions/templates`; `GET /v1/functions/templates/:templateId` | `project/compute/templates.rs` |
| `/projects/$projectId/functions/create/template/$templateId` | `GET /v1/functions/templates/:templateId`; `POST /v1/functions/:functionId/deployments/template` | `compute/templates.rs`, `compute/remote.rs::template` |
| `/projects/$projectId/functions/create/repository/$repository` | `POST /v1/functions/:functionId/deployments/vcs` | `compute/remote.rs::vcs` |
| `/projects/$projectId/functions/$functionId/deployments` (partial) | `POST /v1/functions/:functionId/deployments/vcs` and `.../template` | `compute/remote.rs` |
| `/projects/$projectId/sites/create/templates/$template` | `GET /v1/sites/templates/:templateId`; `POST /v1/sites/:siteId/deployments/template` | `compute/templates.rs`, `compute/remote.rs::template` |
| `/projects/$projectId/sites/create/repositories/$installationId/$repositoryId` | `POST /v1/sites/:siteId/deployments/vcs` | `compute/remote.rs::vcs` |
| `/projects/$projectId/sites/$siteId/deployments` (partial) | `POST /v1/sites/:siteId/deployments/vcs` and `.../template` | `compute/remote.rs` |
| `/projects/$projectId/auth/users/$userId` | `PATCH /v1/users/:userId/mfa`; `DELETE /v1/users/:userId/mfa/authenticators/:type` | `account/users/mfa.rs` |
| `/projects/$projectId/videos/profiles` | Project video-profile list/create/update/delete | `project/videos.rs` |

The Worker also now serves the admin routes that had no Console caller:
`/v1/users/:userId/mfa/recovery-codes` (GET/PATCH/PUT) and
`/v1/users/:userId/passkeys*` (GET/PATCH/DELETE). Only the Console screens are
missing for those two features.

No UI route in the in-scope Console surface currently depends on a Worker
route that is absent from this tree. Cloud-only routes still depend on absent
control-plane APIs (section 4.3).

## 7. Re-check

```sh
# Inventory and generated tree
find apps/console/src/routes -type f | wc -l
grep -c "from './routes/" apps/console/src/routeTree.gen.ts

# Guards and boundaries
grep -rl "beforeLoad" apps/console/src/routes | wc -l
grep -rl "throw redirect\\|redirect({" apps/console/src/routes | wc -l
grep -rl "notFoundComponent" apps/console/src/routes
grep -rl "pendingComponent" apps/console/src/routes

# Profile and RBAC gates
grep -rl "getActiveProfileFeatures\\|isCloudProfile\\|useConsoleProfile" apps/console/src/routes | wc -l
grep -rl "console-rbac-loader" apps/console/src/routes | wc -l

# API-gap cross-check
grep -rn "smtp\\|ldap\\|templates\\|deployments/vcs" docs/console-api-coverage.md docs/sdk-api-coverage.md
grep -rn "smtp\\|ldap\\|videos/profiles\\|users/:userId/mfa" docs/api-mapping.md
grep -rn "smtp::Route\\|ldap::Route\\|videos::Route\\|mfa::Operation\\|deployments/template" crates/fullboard/worker/src
```

The Console was not built or run. A UI runtime pass requires Bun, dependency
installation (`apps/console/node_modules`), a running Worker, and a browser
session; none was available in this snapshot.

## Appendix A. Full route inventory

Paths are relative to `apps/console/src/routes/`. Status codes: **W** wired,
**B** blocked, **C** cloud-only, **F** frontend-only, **M** missing, **L** local
(non-UI handler). `†` marks a Cloud-only route with no profile guard. The
reference column is the first page component imported by the route; `-` means
the route is a loader/redirect/API handler with no page component of its own.

### A.1 Shell/layout (5)

wired 5, blocked 0, cloud-only 0, frontend-only 0, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `__root.tsx` | shell | W | pathless layout |
| `_auth.tsx` | shell | W | pathless layout |
| `_marketing.tsx` | shell | W | pathless layout |
| `_protected.tsx` | shell | W | pathless layout |
| `_public.tsx` | shell | W | pathless layout |

### A.2 Auth (16)

wired 11, blocked 0, cloud-only 5, frontend-only 0, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_auth/agent.mcp.callback.tsx` | agent | C | - |
| `_auth/assistant.mcp.callback.tsx` | agent | C | - |
| `_auth/auth.alerts.unsubscribe.tsx` | auth | W | `alerts/unsubscribe/View.tsx` |
| `_auth/auth.magic-url.tsx` | auth | W | - |
| `_auth/auth.oauth2.failure.tsx` | auth | W | - |
| `_auth/auth.oauth2.success.tsx` | auth | W | - |
| `_auth/education.join.tsx` | education | C | `education/join/View.tsx` |
| `_auth/join.tsx` | auth | W | - |
| `_auth/mfa.tsx` | auth | W | - |
| `_auth/oauth2.consent.tsx` | auth/oauth2 server | C | - |
| `_auth/oauth2.device.tsx` | auth/oauth2 server | C | - |
| `_auth/recovery.tsx` | auth | W | - |
| `_auth/sign-in.tsx` | auth | W | - |
| `_auth/sign-out.tsx` | auth | W | - |
| `_auth/sign-up.tsx` | auth | W | - |
| `_auth/verify-email.tsx` | auth | W | - |

### A.3 Account (12)

wired 7, blocked 0, cloud-only 5, frontend-only 0, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_public/account.affiliates.tsx` | account/billing | C | `account/Affiliates.tsx` |
| `_public/account.applications.tsx` | account/billing | C | `account/Applications.tsx` |
| `_public/account.billing-addresses.tsx` | account/billing | C | `account/BillingAddressesPage.tsx` |
| `_public/account.index.tsx` | account | W | `account/General.tsx` |
| `_public/account.notifications.tsx` | account/notifications | W | `account/Notifications.tsx` |
| `_public/account.payment-methods.tsx` | account/billing | C | `account/PaymentMethodsPage.tsx` |
| `_public/account.payments.tsx` | account/billing | C | - |
| `_public/account.security.tsx` | account | W | `account/Security.tsx` |
| `_public/account.sessions.tsx` | account | W | `account/Sessions.tsx` |
| `_public/account.tsx` | account | W | `account/View.tsx` |
| `_public/impersonate.$userId.tsx` | account/impersonation | W | `impersonate/$userId/View.tsx` |
| `_public/impersonate.index.tsx` | account/impersonation | W | `impersonate/$userId/View.tsx` |

### A.4 Organization (48)

wired 7, blocked 0, cloud-only 41, frontend-only 0, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_public/organizations.$orgId.agent.$agentId.tsx` | agent | C | `agent/AgentsView.tsx` |
| `_public/organizations.$orgId.agent.automations.$automationId.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.automations.create.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.automations.index.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.automations.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.index.tsx` | agent | C | `agent/AgentsView.tsx` |
| `_public/organizations.$orgId.agent.settings.index.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.settings.mcp.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.settings.memory.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.settings.models.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.settings.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.settings.usage.tsx` | agent | C | - |
| `_public/organizations.$orgId.agent.tsx` | agent | C | `agent/Layout.tsx` |
| `_public/organizations.$orgId.apps.$appId.branding.tsx` | organization/apps | C | - |
| `_public/organizations.$orgId.apps.$appId.index.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.installations.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/installations/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.keys.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/keys/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.legal.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/legal/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.oauth.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/oauth/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.secrets.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/secrets/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.settings.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/settings/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.support.tsx` | organization/billing | C | `organizations/$orgId/apps/$appId/support/View.tsx` |
| `_public/organizations.$orgId.apps.$appId.tsx` | organization/apps | C | `organizations/$orgId/apps/$appId/Layout.tsx` |
| `_public/organizations.$orgId.apps.index.tsx` | organization/apps | C | - |
| `_public/organizations.$orgId.apps.tsx` | organization/apps | C | - |
| `_public/organizations.$orgId.billing.tsx` | organization/billing | C | - |
| `_public/organizations.$orgId.domains.$domainId.index.tsx` | organization/domains | C | `organizations/$orgId/domains/$domainId/View.tsx` |
| `_public/organizations.$orgId.domains.$domainId.settings.tsx` | organization/domains | C | `organizations/$orgId/domains/$domainId/View.tsx` |
| `_public/organizations.$orgId.domains.$domainId.tsx` | organization/domains | C | - |
| `_public/organizations.$orgId.domains.buy.tsx` | organization/domains | C | `organizations/$orgId/domains/_components/BuyDomainWizard.tsx` |
| `_public/organizations.$orgId.domains.continue.tsx` | organization/domains | C | - |
| `_public/organizations.$orgId.domains.index.tsx` | organization/domains | C | `organizations/$orgId/domains/View.tsx` |
| `_public/organizations.$orgId.domains.transfer-in.tsx` | organization/domains | C | `organizations/$orgId/domains/_components/TransferDomainInWizard.tsx` |
| `_public/organizations.$orgId.domains.tsx` | organization/domains | C | - |
| `_public/organizations.$orgId.index.tsx` | organization | W | - |
| `_public/organizations.$orgId.marketplace.$appId.index.tsx` | organization/marketplace | C | `organizations/$orgId/marketplace/$appId/View.tsx` |
| `_public/organizations.$orgId.marketplace.index.tsx` | organization/marketplace | C | `organizations/$orgId/marketplace/View.tsx` |
| `_public/organizations.$orgId.marketplace.tsx` | organization/marketplace | C | - |
| `_public/organizations.$orgId.members.tsx` | organization | W | - |
| `_public/organizations.$orgId.settings.billing.tsx` | organization/billing | C | - |
| `_public/organizations.$orgId.settings.compliance.tsx` | organization/billing | C | - |
| `_public/organizations.$orgId.settings.danger-zone.tsx` | organization | W | - |
| `_public/organizations.$orgId.settings.members.tsx` | organization | W | - |
| `_public/organizations.$orgId.settings.oauth-apps.tsx` | organization/billing | C | - |
| `_public/organizations.$orgId.settings.partners.tsx` | organization/settings | W | - |
| `_public/organizations.$orgId.settings.tsx` | organization | W | - |
| `_public/organizations.$orgId.support.tsx` | organization/billing | C | `organizations/$orgId/support/SupportWizardFullscreen.tsx` |
| `_public/organizations.$orgId.tsx` | organization | W | `organizations/$orgId/overview/View.tsx` |

### A.5 Project (282)

wired 206, blocked 0, cloud-only 74, frontend-only 1, missing 1, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_public/projects.$projectId.activity.tsx` | project/activity | C | `projects/$projectId/activity/View.tsx` |
| `_public/projects.$projectId.advisor.tsx` | project/advisor | M | `projects/$projectId/shared/ComingSoon.tsx` |
| `_public/projects.$projectId.agents.tsx` | project/agents | C | `projects/$projectId/agents/View.tsx` |
| `_public/projects.$projectId.analytics.$propertyId.index.tsx` | project/analytics | C | `projects/$projectId/analytics/$propertyId/View.tsx` |
| `_public/projects.$projectId.analytics.$propertyId.settings.tsx` | project/analytics | C | `projects/$projectId/analytics/$propertyId/settings/View.tsx` |
| `_public/projects.$projectId.analytics.$propertyId.tsx` | project/analytics | C | - |
| `_public/projects.$projectId.analytics.add.tsx` | project/analytics | C | `projects/$projectId/analytics/add/View.tsx` |
| `_public/projects.$projectId.analytics.tsx` | project/analytics | C | `projects/$projectId/analytics/View.tsx` |
| `_public/projects.$projectId.api-keys.tsx` | project/other | W | `projects/$projectId/api-keys/View.tsx` |
| `_public/projects.$projectId.apps.add.tsx` | project/apps | W | `projects/$projectId/apps/add/View.tsx` |
| `_public/projects.$projectId.apps.tsx` | project/apps | W | `projects/$projectId/apps/View.tsx` |
| `_public/projects.$projectId.auth.index.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.oauth2-server.apps.tsx` | project/auth/oauth2-server | C | - |
| `_public/projects.$projectId.auth.oauth2-server.settings.tsx` | project/auth/oauth2-server | C | - |
| `_public/projects.$projectId.auth.oauth2-server.tsx` | project/auth/oauth2-server | C | - |
| `_public/projects.$projectId.auth.policies.emails.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.memberships.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.passkeys.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.passwords.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.realtime.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.sessions.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.policies.users.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.security.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.settings.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.social-providers.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.teams.$teamId.activity.tsx` | project/auth/teams | C | `projects/$projectId/auth/teams/View.tsx` |
| `_public/projects.$projectId.auth.teams.$teamId.members.tsx` | project/auth | W | `projects/$projectId/auth/teams/View.tsx` |
| `_public/projects.$projectId.auth.teams.$teamId.tsx` | project/auth | W | `projects/$projectId/auth/teams/View.tsx` |
| `_public/projects.$projectId.auth.teams.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.templates.tsx` | project/auth | W | - |
| `_public/projects.$projectId.auth.tsx` | project/auth | W | `projects/$projectId/auth/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.activity.tsx` | project/auth/users | C | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.identities.tsx` | project/auth/users | W | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.memberships.tsx` | project/auth/users | W | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.sessions.tsx` | project/auth/users | W | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.targets.tsx` | project/auth/users | W | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.$userId.tsx` | project/auth/users | W | `projects/$projectId/auth/users/View.tsx` |
| `_public/projects.$projectId.auth.users.index.tsx` | project/auth | W | - |
| `_public/projects.$projectId.databases.$databaseId.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.$tableId.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.backups.tsx` | project/databases/cloud settings | C | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.browser.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.backups.tsx` | project/databases/cloud settings | C | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.columns.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.db-security.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.db-settings.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.documents.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.export-import.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.index.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.indexes.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.json.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.monitor.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.security.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.settings.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.$collectionId.visualizer.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.collections.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.db-security.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.export-import.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.index.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.monitor.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.overview.index.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.security.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.settings.index.tsx` | project/databases | W | `projects/$projectId/databases/settings/General.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.settings.replication.tsx` | project/databases/cloud settings | C | `projects/$projectId/databases/settings/Replication.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.settings.security.tsx` | project/databases | W | `projects/$projectId/databases/settings/Security.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.settings.specification.tsx` | project/databases/cloud settings | C | `projects/$projectId/databases/settings/Specification.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.settings.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.backups.tsx` | project/databases/cloud settings | C | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.columns.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.db-security.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.db-settings.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.documents.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.export-import.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.index.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.indexes.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.monitor.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.rows.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.security.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.settings.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.$tableId.visualizer.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tables.tsx` | project/databases | W | - |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.tsx` | project/databases | W | `projects/$projectId/databases/_components/DatabaseOperationsLockContext.tsx` |
| `_public/projects.$projectId.databases.$dbKind.$databaseId.visualizer.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.create.tsx` | project/databases | W | `projects/$projectId/databases/create/CreateDatabaseWizardView.tsx` |
| `_public/projects.$projectId.databases.index.tsx` | project/databases | W | `projects/$projectId/databases/View.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.backups.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/Backups.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.connect.tsx` | project/databases/dedicated | C | - |
| `_public/projects.$projectId.databases.mysql.$databaseId.connections.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/MysqlConnectionDetails.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.index.tsx` | project/databases/dedicated | C | - |
| `_public/projects.$projectId.databases.mysql.$databaseId.monitor.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/Monitor.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.roles.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/MysqlRolesView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.compute.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Compute.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.index.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/General.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.maintenance.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Maintenance.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.network.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Network.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.pitr.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Pitr.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.replication.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Replication.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.storage.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/Storage.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.settings.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/settings/MysqlDatabaseSettingsLayout.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.sql.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/mysql-tab-route-loader.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.columns.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.indexes.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.rows.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/MysqlTableRowsView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.security.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/MysqlTableSecurityView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.settings.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tables.$tableId.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/MysqlTableLayout.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/_components/DatabaseTypeUnavailable.tsx` |
| `_public/projects.$projectId.databases.mysql.$databaseId.visualizer.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/mysql/SchemaVisualizer.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.backups.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/Backups.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.connect.tsx` | project/databases/dedicated | C | - |
| `_public/projects.$projectId.databases.postgres.$databaseId.connections.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/PostgresConnectionDetails.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.enums.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/SchemaEnums.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.extensions.tsx` | project/databases/dedicated | C | - |
| `_public/projects.$projectId.databases.postgres.$databaseId.index.tsx` | project/databases/dedicated | C | - |
| `_public/projects.$projectId.databases.postgres.$databaseId.monitor.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/Monitor.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.roles.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/PostgresRolesView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.compute.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Compute.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.extensions.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Extensions.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.index.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/General.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.maintenance.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Maintenance.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.network.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Network.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.pitr.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Pitr.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.replication.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Replication.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.storage.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/Storage.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.settings.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/settings/PostgresDatabaseSettingsLayout.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.sql.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/postgres-tab-route-loader.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.columns.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.indexes.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.rows.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/PostgresTableRowsView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.security.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/PostgresTableSecurityView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.settings.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/TableStructureView.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tables.$tableId.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/PostgresTableLayout.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/_components/DatabaseTypeUnavailable.tsx` |
| `_public/projects.$projectId.databases.postgres.$databaseId.visualizer.tsx` | project/databases/dedicated | C | `projects/$projectId/databases/postgres/SchemaVisualizer.tsx` |
| `_public/projects.$projectId.databases.tsx` | project/databases | W | - |
| `_public/projects.$projectId.environments.create.tsx` | project/environments | C | `projects/$projectId/environments/create/CreateEnvironmentWizardView.tsx` |
| `_public/projects.$projectId.explorer.tsx` | project/playground | W | - |
| `_public/projects.$projectId.firewall.create.tsx` | project/firewall | C | `projects/$projectId/firewall/create/View.tsx` |
| `_public/projects.$projectId.firewall.index.tsx` | project/firewall | C | - |
| `_public/projects.$projectId.firewall.tsx` | project/firewall | C | - |
| `_public/projects.$projectId.functions.$functionId.deployments.$deploymentId.index.tsx` | project/functions | W | `projects/$projectId/functions/deployments/$deploymentId/View.tsx` |
| `_public/projects.$projectId.functions.$functionId.deployments.index.tsx` | project/functions | W | `projects/$projectId/functions/Deployments.tsx` |
| `_public/projects.$projectId.functions.$functionId.deployments.tsx` | project/functions | W | - |
| `_public/projects.$projectId.functions.$functionId.domains.add.tsx` | project/functions | W | `projects/$projectId/functions/domains/AddDomainWizard.tsx` |
| `_public/projects.$projectId.functions.$functionId.domains.index.tsx` | project/functions | W | `projects/$projectId/functions/Domains.tsx` |
| `_public/projects.$projectId.functions.$functionId.domains.tsx` | project/functions | W | - |
| `_public/projects.$projectId.functions.$functionId.executions.tsx` | project/functions | W | `projects/$projectId/functions/Executions.tsx` |
| `_public/projects.$projectId.functions.$functionId.firewall.tsx` | project/functions | W | `projects/$projectId/firewall/Firewall.tsx` |
| `_public/projects.$projectId.functions.$functionId.index.tsx` | project/functions | W | `projects/$projectId/functions/Overview.tsx` |
| `_public/projects.$projectId.functions.$functionId.security.tsx` | project/functions | W | `projects/$projectId/functions/Security.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.build.tsx` | project/functions | W | `projects/$projectId/functions/settings/Build.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.danger-zone.tsx` | project/functions | W | - |
| `_public/projects.$projectId.functions.$functionId.settings.executions.tsx` | project/functions | W | `projects/$projectId/functions/settings/Executions.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.git.tsx` | project/functions | W | `projects/$projectId/functions/settings/Git.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.index.tsx` | project/functions | W | `projects/$projectId/functions/settings/General.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.runtime.tsx` | project/functions | W | `projects/$projectId/functions/settings/Runtime.tsx` |
| `_public/projects.$projectId.functions.$functionId.settings.tsx` | project/functions | W | `projects/$projectId/functions/settings/FunctionSettingsLayout.tsx` |
| `_public/projects.$projectId.functions.$functionId.tsx` | project/functions | W | `projects/$projectId/functions/Layout.tsx` |
| `_public/projects.$projectId.functions.$functionId.usage.$categoryId.tsx` | project/functions | W | `projects/$projectId/shared/ResourceUsage.tsx` |
| `_public/projects.$projectId.functions.$functionId.usage.tsx` | project/functions | W | `projects/$projectId/shared/ResourceUsage.tsx` |
| `_public/projects.$projectId.functions.$functionId.variables.tsx` | project/functions | W | `projects/$projectId/functions/Variables.tsx` |
| `_public/projects.$projectId.functions.create.deploy.tsx` | project/functions | W | `projects/$projectId/functions/create/DeployFromUrlView.tsx` |
| `_public/projects.$projectId.functions.create.deploying.tsx` | project/functions | W | `projects/$projectId/functions/create/DeployingView.tsx` |
| `_public/projects.$projectId.functions.create.index.tsx` | project/functions | W | `projects/$projectId/functions/create/CreateFunctionView.tsx` |
| `_public/projects.$projectId.functions.create.manual.tsx` | project/functions | W | `projects/$projectId/functions/create/ManualCreateView.tsx` |
| `_public/projects.$projectId.functions.create.repository.$repository.tsx` | project/functions/deploy | W | `projects/$projectId/functions/create/RepositoryConfigView.tsx` |
| `_public/projects.$projectId.functions.create.template.$templateId.tsx` | project/functions/templates | W | `projects/$projectId/functions/create/TemplateConfigView.tsx` |
| `_public/projects.$projectId.functions.create.tsx` | project/functions | W | `projects/$projectId/functions/create/WizardContext.tsx` |
| `_public/projects.$projectId.functions.editor.tsx` | project/functions | W | `projects/$projectId/functions/editor/View.tsx` |
| `_public/projects.$projectId.functions.index.tsx` | project/functions | W | `projects/$projectId/functions/View.tsx` |
| `_public/projects.$projectId.functions.templates.tsx` | project/functions/templates | W | `projects/$projectId/functions/templates/View.tsx` |
| `_public/projects.$projectId.functions.tsx` | project/functions | W | `projects/$projectId/functions/View.tsx` |
| `_public/projects.$projectId.imagine.tsx` | project/imagine | F | `projects/$projectId/imagine/View.tsx` |
| `_public/projects.$projectId.index.tsx` | project/other | W | - |
| `_public/projects.$projectId.messaging.$messageId.index.tsx` | project/messaging | W | `projects/$projectId/messaging/$messageId/View.tsx` |
| `_public/projects.$projectId.messaging.$messageId.settings.tsx` | project/messaging | W | `projects/$projectId/messaging/$messageId/View.tsx` |
| `_public/projects.$projectId.messaging.$messageId.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.messaging.index.tsx` | project/messaging | W | `projects/$projectId/messaging/View.tsx` |
| `_public/projects.$projectId.messaging.providers.$providerId.activity.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.messaging.providers.$providerId.index.tsx` | project/messaging | W | `projects/$projectId/messaging/providers/$providerId/View.tsx` |
| `_public/projects.$projectId.messaging.providers.$providerId.settings.tsx` | project/messaging | W | `projects/$projectId/messaging/providers/$providerId/View.tsx` |
| `_public/projects.$projectId.messaging.providers.$providerId.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.messaging.providers.create.tsx` | project/messaging | W | `projects/$projectId/messaging/providers/create/CreateProviderWizardView.tsx` |
| `_public/projects.$projectId.messaging.providers.index.tsx` | project/messaging | W | `projects/$projectId/messaging/View.tsx` |
| `_public/projects.$projectId.messaging.topics.$topicId.activity.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.messaging.topics.$topicId.index.tsx` | project/messaging | W | `projects/$projectId/messaging/topics/$topicId/View.tsx` |
| `_public/projects.$projectId.messaging.topics.$topicId.settings.tsx` | project/messaging | W | `projects/$projectId/messaging/TopicSettings.tsx` |
| `_public/projects.$projectId.messaging.topics.$topicId.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.messaging.topics.index.tsx` | project/messaging | W | `projects/$projectId/messaging/View.tsx` |
| `_public/projects.$projectId.messaging.tsx` | project/messaging | W | - |
| `_public/projects.$projectId.monitors.alerts.tsx` | project/monitors | W | `projects/$projectId/monitors/alerts/AlertHistory.tsx` |
| `_public/projects.$projectId.monitors.index.tsx` | project/monitors | W | `projects/$projectId/monitors/Monitors.tsx` |
| `_public/projects.$projectId.monitors.tsx` | project/monitors | W | `projects/$projectId/monitors/Layout.tsx` |
| `_public/projects.$projectId.onboarding.tsx` | project/other | W | `projects/$projectId/onboarding/View.tsx` |
| `_public/projects.$projectId.overview.tsx` | project/other | W | `projects/$projectId/overview/Overview.tsx` |
| `_public/projects.$projectId.playground.tsx` | project/playground | W | `projects/$projectId/playground/View.tsx` |
| `_public/projects.$projectId.realtime.channels.tsx` | project/realtime | W | - |
| `_public/projects.$projectId.realtime.debugger.tsx` | project/realtime | W | - |
| `_public/projects.$projectId.realtime.index.tsx` | project/realtime | W | - |
| `_public/projects.$projectId.realtime.messages.tsx` | project/realtime | W | - |
| `_public/projects.$projectId.realtime.tsx` | project/realtime | W | - |
| `_public/projects.$projectId.reviews.$reviewId.tsx` | project/reviews | W | `projects/$projectId/reviews/$reviewId/View.tsx` |
| `_public/projects.$projectId.reviews.index.tsx` | project/reviews | W | `projects/$projectId/reviews/View.tsx` |
| `_public/projects.$projectId.reviews.learnings.tsx` | project/reviews | W | `projects/$projectId/reviews/View.tsx` |
| `_public/projects.$projectId.reviews.performance.tsx` | project/reviews | W | `projects/$projectId/reviews/View.tsx` |
| `_public/projects.$projectId.reviews.repositories.tsx` | project/reviews | W | `projects/$projectId/reviews/View.tsx` |
| `_public/projects.$projectId.reviews.tsx` | project/reviews | W | - |
| `_public/projects.$projectId.settings.domains.add.tsx` | project/settings/domains | W | `projects/$projectId/settings/domains/AddDomainWizard.tsx` |
| `_public/projects.$projectId.settings.domains.index.tsx` | project/settings/domains | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.domains.tsx` | project/settings/domains | W | - |
| `_public/projects.$projectId.settings.firewall.tsx` | project/firewall | C | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.identity-servers.ldap.tsx` | project/settings/ldap | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.identity-servers.tsx` | project/settings | W | - |
| `_public/projects.$projectId.settings.index.tsx` | project/settings | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.migrations.import.tsx` | project/settings | W | `projects/$projectId/settings/migrations/ImportWizardView.tsx` |
| `_public/projects.$projectId.settings.migrations.index.tsx` | project/settings | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.migrations.tsx` | project/settings | W | - |
| `_public/projects.$projectId.settings.smtp.tsx` | project/settings/smtp | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.tsx` | project/settings | W | - |
| `_public/projects.$projectId.settings.variables.tsx` | project/settings | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.settings.webhooks.tsx` | project/settings | W | `projects/$projectId/settings/View.tsx` |
| `_public/projects.$projectId.sites.$siteId.deployments.$deploymentId.index.tsx` | project/sites | W | `projects/$projectId/sites/deployments/$deploymentId/View.tsx` |
| `_public/projects.$projectId.sites.$siteId.deployments.$deploymentId.tsx` | project/sites | W | `projects/$projectId/sites/deployments/$deploymentId/View.tsx` |
| `_public/projects.$projectId.sites.$siteId.deployments.index.tsx` | project/sites | W | `projects/$projectId/sites/Deployments.tsx` |
| `_public/projects.$projectId.sites.$siteId.deployments.tsx` | project/sites | W | - |
| `_public/projects.$projectId.sites.$siteId.domains.add.tsx` | project/sites | W | `projects/$projectId/sites/domains/AddDomainWizard.tsx` |
| `_public/projects.$projectId.sites.$siteId.domains.index.tsx` | project/sites | W | `projects/$projectId/sites/Domains.tsx` |
| `_public/projects.$projectId.sites.$siteId.domains.tsx` | project/sites | W | - |
| `_public/projects.$projectId.sites.$siteId.firewall.tsx` | project/sites | W | `projects/$projectId/firewall/Firewall.tsx` |
| `_public/projects.$projectId.sites.$siteId.index.tsx` | project/sites | W | `projects/$projectId/sites/Overview.tsx` |
| `_public/projects.$projectId.sites.$siteId.logs.tsx` | project/sites | W | `projects/$projectId/sites/Logs.tsx` |
| `_public/projects.$projectId.sites.$siteId.settings.build.tsx` | project/sites | W | `projects/$projectId/sites/settings/Build.tsx` |
| `_public/projects.$projectId.sites.$siteId.settings.danger-zone.tsx` | project/sites | W | - |
| `_public/projects.$projectId.sites.$siteId.settings.git.tsx` | project/sites | W | `projects/$projectId/sites/settings/Git.tsx` |
| `_public/projects.$projectId.sites.$siteId.settings.index.tsx` | project/sites | W | `projects/$projectId/sites/settings/General.tsx` |
| `_public/projects.$projectId.sites.$siteId.settings.runtime.tsx` | project/sites | W | `projects/$projectId/sites/settings/Runtime.tsx` |
| `_public/projects.$projectId.sites.$siteId.settings.tsx` | project/sites | W | `projects/$projectId/sites/settings/SiteSettingsLayout.tsx` |
| `_public/projects.$projectId.sites.$siteId.tsx` | project/sites | W | `projects/$projectId/sites/Layout.tsx` |
| `_public/projects.$projectId.sites.$siteId.usage.$categoryId.tsx` | project/sites | W | `projects/$projectId/shared/ResourceUsage.tsx` |
| `_public/projects.$projectId.sites.$siteId.usage.tsx` | project/sites | W | `projects/$projectId/shared/ResourceUsage.tsx` |
| `_public/projects.$projectId.sites.$siteId.variables.tsx` | project/sites | W | `projects/$projectId/sites/Variables.tsx` |
| `_public/projects.$projectId.sites.create.deploy.tsx` | project/sites | W | `projects/$projectId/sites/create/QuickDeployView.tsx` |
| `_public/projects.$projectId.sites.create.deploying.tsx` | project/sites | W | `projects/$projectId/sites/create/DeployingView.tsx` |
| `_public/projects.$projectId.sites.create.finish.tsx` | project/sites | W | - |
| `_public/projects.$projectId.sites.create.index.tsx` | project/sites | W | `projects/$projectId/sites/create/CreateSiteView.tsx` |
| `_public/projects.$projectId.sites.create.manual.tsx` | project/sites | W | `projects/$projectId/sites/create/ManualUploadView.tsx` |
| `_public/projects.$projectId.sites.create.repositories.$installationId.$repositoryId.tsx` | project/sites/deploy | W | `projects/$projectId/sites/create/RepositoryConfigView.tsx` |
| `_public/projects.$projectId.sites.create.templates.$template.tsx` | project/sites/templates | W | `projects/$projectId/sites/create/TemplateConfigView.tsx` |
| `_public/projects.$projectId.sites.create.tsx` | project/sites | W | `projects/$projectId/sites/create/WizardContext.tsx` |
| `_public/projects.$projectId.sites.index.tsx` | project/sites | W | `projects/$projectId/sites/View.tsx` |
| `_public/projects.$projectId.storage.$bucketId.index.tsx` | project/storage | W | `projects/$projectId/storage/$bucketId/View.tsx` |
| `_public/projects.$projectId.storage.$bucketId.security.tsx` | project/storage | W | `projects/$projectId/storage/$bucketId/View.tsx` |
| `_public/projects.$projectId.storage.$bucketId.settings.tsx` | project/storage | W | `projects/$projectId/storage/$bucketId/View.tsx` |
| `_public/projects.$projectId.storage.$bucketId.tsx` | project/storage | W | - |
| `_public/projects.$projectId.storage.index.tsx` | project/storage | W | `projects/$projectId/storage/View.tsx` |
| `_public/projects.$projectId.storage.tsx` | project/storage | W | `projects/$projectId/storage/_components/WorkspaceLayout.tsx` |
| `_public/projects.$projectId.stores.$appId.index.tsx` | project/distribution | C† | `projects/$projectId/stores/$appId/View.tsx` |
| `_public/projects.$projectId.stores.index.tsx` | project/distribution | C† | `projects/$projectId/stores/View.tsx` |
| `_public/projects.$projectId.stores.tsx` | project/distribution | C† | - |
| `_public/projects.$projectId.tsx` | project/other | W | `projects/$projectId/shared/ProjectEnvironmentBanner.tsx` |
| `_public/projects.$projectId.usage.$categoryId.$metricId.tsx` | project/usage | W | - |
| `_public/projects.$projectId.usage.$categoryId.tsx` | project/usage | W | `projects/$projectId/usage/CategoryView.tsx` |
| `_public/projects.$projectId.usage.alerts.tsx` | project/usage | W | - |
| `_public/projects.$projectId.usage.index.tsx` | project/usage | W | `projects/$projectId/usage/usage-nav.tsx` |
| `_public/projects.$projectId.usage.monitors.tsx` | project/usage | W | - |
| `_public/projects.$projectId.usage.tsx` | project/usage | W | `projects/$projectId/usage/Layout.tsx` |
| `_public/projects.$projectId.videos.$videoId.captions.$captionId.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/captions/$captionId/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.captions.create.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/captions/create/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.captions.index.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/captions/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.index.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.install.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/install/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.renditions.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/renditions/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.settings.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/settings/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.streaming.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/streaming/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.timeline.tsx` | project/videos | W | `projects/$projectId/videos/$videoId/timeline/View.tsx` |
| `_public/projects.$projectId.videos.$videoId.tsx` | project/videos | W | `projects/$projectId/videos/Layout.tsx` |
| `_public/projects.$projectId.videos.index.tsx` | project/videos | W | `projects/$projectId/videos/View.tsx` |
| `_public/projects.$projectId.videos.profiles.tsx` | project/videos | W | `projects/$projectId/videos/profiles/View.tsx` |
| `_public/projects.$projectId.videos.tsx` | project/videos | W | `projects/$projectId/videos/_components/player/VideoInspectorContext.tsx` |

### A.6 Agent (14)

wired 0, blocked 0, cloud-only 14, frontend-only 0, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_public/agent.$agentId.tsx` | agent | C | - |
| `_public/agent.automations.$automationId.tsx` | agent | C | - |
| `_public/agent.automations.create.tsx` | agent | C | - |
| `_public/agent.automations.index.tsx` | agent | C | - |
| `_public/agent.automations.tsx` | agent | C | - |
| `_public/agent.index.tsx` | agent | C | - |
| `_public/agent.settings.index.tsx` | agent | C | - |
| `_public/agent.settings.mcp.tsx` | agent | C | - |
| `_public/agent.settings.memory.tsx` | agent | C | - |
| `_public/agent.settings.models.tsx` | agent | C | - |
| `_public/agent.settings.tsx` | agent | C | - |
| `_public/agent.settings.usage.tsx` | agent | C | - |
| `_public/agent.tsx` | agent | C | - |
| `_public/assistant.tsx` | agent | C | - |

### A.7 Marketing (43)

wired 0, blocked 0, cloud-only 1, frontend-only 42, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_marketing/affiliates.tsx` | marketing | F | `affiliates/View.tsx` |
| `_marketing/agencies.tsx` | marketing | F | `solutions/View.tsx` |
| `_marketing/alternative-to.$competitor.tsx` | marketing | F | `alternative-to/$competitor/View.tsx` |
| `_marketing/assets.tsx` | marketing | F | `assets/View.tsx` |
| `_marketing/baa.tsx` | marketing | F | `legal/View.tsx` |
| `_marketing/blog.$page.tsx` | marketing | F | `blog/View.tsx` |
| `_marketing/blog.author.$author.tsx` | marketing | F | `blog/PostView.tsx` |
| `_marketing/blog.categories.$category.tsx` | marketing | F | `blog/PostView.tsx` |
| `_marketing/blog.index.tsx` | marketing | F | `blog/View.tsx` |
| `_marketing/blog.post.$slug.tsx` | marketing | F | `blog/PostView.tsx` |
| `_marketing/changelog.entry.$entry.tsx` | marketing | F | `changelog/ChangelogSeenSync.tsx` |
| `_marketing/changelog.index.tsx` | marketing | F | `changelog/ChangelogSeenSync.tsx` |
| `_marketing/community.tsx` | marketing | F | `community/View.tsx` |
| `_marketing/company.tsx` | marketing | F | `company/View.tsx` |
| `_marketing/cookies.tsx` | marketing | F | `legal/View.tsx` |
| `_marketing/domains.tsx` | marketing | F | `domains/View.tsx` |
| `_marketing/education.tsx` | marketing | F | `education/View.tsx` |
| `_marketing/enterprise.tsx` | marketing | F | `enterprise/View.tsx` |
| `_marketing/for-agents.tsx` | marketing | F | `for-agents/View.tsx` |
| `_marketing/home.tsx` | marketing | F | `home/View.tsx` |
| `_marketing/home1.tsx` | marketing | F | `home/View.tsx` |
| `_marketing/index.tsx` | marketing | F | `home/View.tsx` |
| `_marketing/init.$ticketId.tsx` | marketing | F | `init/ticket/View.tsx` |
| `_marketing/innovation-teams.tsx` | marketing | F | `solutions/View.tsx` |
| `_marketing/integrations.$slug.tsx` | marketing | F | `integrations/DetailView.tsx` |
| `_marketing/integrations.index.tsx` | marketing | F | `integrations/View.tsx` |
| `_marketing/partners.tsx` | marketing | F | `partners/View.tsx` |
| `_marketing/pricing.tsx` | marketing | F | `pricing/View.tsx` |
| `_marketing/privacy.tsx` | marketing | F | `legal/View.tsx` |
| `_marketing/products.$productId.tsx` | marketing | F | `products/ProductPageLayout.tsx` |
| `_marketing/secret.$variant.tsx` | marketing | F | `secret/View.tsx` |
| `_marketing/startups.tsx` | marketing | F | `solutions/View.tsx` |
| `_marketing/terms.tsx` | marketing | F | `legal/View.tsx` |
| `_marketing/threads.$threadId.tsx` | marketing | F | `threads/ThreadDetailView.tsx` |
| `_marketing/threads.authors.$authorId.tsx` | marketing | F | `threads/AuthorView.tsx` |
| `_marketing/threads.index.tsx` | marketing | F | `threads/View.tsx` |
| `discord.tsx` | marketing | F | - |
| `generator.tsx` | marketing/generator | F | `generator/GeneratorLayout.tsx` |
| `generator/$generationId.tsx` | marketing/generator | F | `generator/CoverView.tsx` |
| `generator/diagrams/$generationId.tsx` | marketing/generator | F | `generator/DiagramsView.tsx` |
| `generator/diagrams/index.tsx` | marketing/generator | F | `generator/DiagramsView.tsx` |
| `generator/index.tsx` | marketing/generator | F | `generator/CoverView.tsx` |
| `i.$linkId.tsx` | account/affiliates | C | - |

### A.8 Docs (8)

wired 0, blocked 0, cloud-only 0, frontend-only 8, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `docs.tsx` | docs | F | - |
| `docs/$.tsx` | docs | F | `docs/View.tsx` |
| `docs/index.tsx` | docs | F | `docs/DocsHome.tsx` |
| `docs/partners.index.tsx` | docs | F | `docs/DocsPartnersHome.tsx` |
| `docs/quick-starts.tsx` | docs | F | `docs/quick-starts/View.tsx` |
| `docs/references.$version.$platform.$service.tsx` | docs | F | `docs/references/ApiReferenceServiceView.tsx` |
| `docs/references.$version.models.$model.tsx` | docs | F | `docs/references/ApiReferenceModelView.tsx` |
| `docs/tutorials.tsx` | docs | F | `docs/tutorials/View.tsx` |

### A.9 Public misc (33)

wired 5, blocked 0, cloud-only 3, frontend-only 25, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_public/app.tsx` | shell | F | - |
| `_public/auth.preview.tsx` | sites/preview auth | W | `auth/preview/View.tsx` |
| `_public/blocks.tsx` | internal preview | F | `blocks/View.tsx` |
| `_public/cache.tsx` | internal preview | F | `cache/View.tsx` |
| `_public/comps.tsx` | internal preview | F | `ui-components/View.tsx` |
| `_public/debug.authorize-contributor-preview.tsx` | debug preview | F | `git/authorize-contributor/View.tsx` |
| `_public/debug.code-editor-preview.tsx` | debug preview | F | `projects/$projectId/functions/editor/View.tsx` |
| `_public/debug.community-share-examples.tsx` | debug preview | F | - |
| `_public/debug.education-join-preview.tsx` | debug preview | F | `education/join/EducationJoinPreview.tsx` |
| `_public/debug.education-plan-preview.tsx` | debug preview | F | - |
| `_public/debug.error-preview.tsx` | debug preview | F | - |
| `_public/debug.impersonate-preview.tsx` | debug preview | F | `impersonate/$userId/View.tsx` |
| `_public/debug.join-invite-preview.tsx` | debug preview | F | - |
| `_public/debug.magic-url-preview.tsx` | debug preview | F | - |
| `_public/debug.mfa-preview.tsx` | debug preview | F | - |
| `_public/debug.oauth2-preview.tsx` | debug preview | F | - |
| `_public/debug.oauth2-relay-preview.tsx` | debug preview | F | - |
| `_public/debug.org-setup-preview.tsx` | debug preview | F | `organizations/$orgId/billing/change-plan/OrganizationSetupProgress.tsx` |
| `_public/debug.recovery-preview.tsx` | debug preview | F | - |
| `_public/debug.reset-preview.tsx` | debug preview | F | - |
| `_public/debug.sign-in-preview.tsx` | debug preview | F | - |
| `_public/debug.sign-up-preview.tsx` | debug preview | F | - |
| `_public/debug.sites-auth-preview.tsx` | debug preview | F | `auth/preview/View.tsx` |
| `_public/debug.verify-email-preview.tsx` | debug preview | F | - |
| `_public/git.authorize-contributor.tsx` | vcs | W | `git/authorize-contributor/View.tsx` |
| `_public/init.tsx` | init | F | - |
| `_public/marketplace.$appId.tsx` | organization/marketplace | C | - |
| `_public/reset.tsx` | auth | W | - |
| `_public/sales.tsx` | billing | F | `sales/SalesWizardFullscreen.tsx` |
| `_public/upgrade.tsx` | billing | C | `organizations/$orgId/billing/ChangePlanWizardFullscreen.tsx` |
| `domains.continue.tsx` | organization/domains | C† | - |
| `player.$videoId.tsx` | project/videos | W | `player/View.tsx` |
| `transfer.tsx` | organization | W | `transfer/AuthGate.tsx` |

### A.10 Scaffold (1)

wired 0, blocked 0, cloud-only 0, frontend-only 1, missing 0, local 0.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_protected/example-protected-route.tsx` | example | F | - |

### A.11 SSR API (30)

wired 0, blocked 0, cloud-only 0, frontend-only 0, missing 0, local 30.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `_api/a2a.tsx` | SSR API | L | Console API handler |
| `_api/ask.tsx` | SSR API | L | Console API handler |
| `_api/bird/api-keys.$apiKeyId.tsx` | SSR API | L | Console API handler |
| `_api/bird/api-keys.tsx` | SSR API | L | Console API handler |
| `_api/bird/domains.tsx` | SSR API | L | Console API handler |
| `_api/bird/senders.tsx` | SSR API | L | Console API handler |
| `_api/blog/rss[.]xml.tsx` | SSR API | L | Console API handler |
| `_api/changelog/rss[.]xml.tsx` | SSR API | L | Console API handler |
| `_api/changelog[.]json.tsx` | SSR API | L | Console API handler |
| `_api/debug.ip.tsx` | SSR API | L | Console API handler |
| `_api/generator/cover.encode.tsx` | SSR API | L | Console API handler |
| `_api/generator/cover.tsx` | SSR API | L | Console API handler |
| `_api/generator/diagram.tsx` | SSR API | L | Console API handler |
| `_api/hello.tsx` | SSR API | L | Console API handler |
| `_api/init/$ticketId/og[.]png.tsx` | SSR API | L | Console API handler |
| `_api/init/calendar/$eventSlug.tsx` | SSR API | L | Console API handler |
| `_api/init/ticket/$eventSlug.tsx` | SSR API | L | Console API handler |
| `_api/og/cover[.]jpg.tsx` | SSR API | L | Console API handler |
| `_api/og/image[.]png.tsx` | SSR API | L | Console API handler |
| `_api/og/init[.]png.tsx` | SSR API | L | Console API handler |
| `_api/openapi[.]json.ts` | SSR API | L | Console API handler |
| `_api/references-api/model.ts` | SSR API | L | Console API handler |
| `_api/references-api/nav-counts.ts` | SSR API | L | Console API handler |
| `_api/references-api/open-api-spec.ts` | SSR API | L | Console API handler |
| `_api/references-api/service.ts` | SSR API | L | Console API handler |
| `_api/resend/api-keys.$apiKeyId.tsx` | SSR API | L | Console API handler |
| `_api/resend/api-keys.tsx` | SSR API | L | Console API handler |
| `_api/resend/domains.tsx` | SSR API | L | Console API handler |
| `_api/schemamap[.]xml.tsx` | SSR API | L | Console API handler |
| `_api/sitemap/news[.]xml.tsx` | SSR API | L | Console API handler |

### A.12 Content export (20)

wired 0, blocked 0, cloud-only 0, frontend-only 0, missing 0, local 20.

| Route source | Feature | Status | Reference |
|---|---|---|---|
| `alternative-to[.]md.tsx` | content export | L | Console export handler |
| `auth[.]md.tsx` | content export | L | Console export handler |
| `blog.llms[.]txt.tsx` | content export | L | Console export handler |
| `blog[.]md.tsx` | content export | L | Console export handler |
| `changelog[.]md.tsx` | content export | L | Console export handler |
| `cli.install[.]ps1.tsx` | content export | L | Console export handler |
| `cli.install[.]sh.tsx` | content export | L | Console export handler |
| `docs[.]md.tsx` | content export | L | Console export handler |
| `for-agents[.]md.tsx` | content export | L | Console export handler |
| `icons.sprite[.]svg.tsx` | content export | L | Console export handler |
| `index[.]md.tsx` | content export | L | Console export handler |
| `integrations[.]md.tsx` | content export | L | Console export handler |
| `llms-full.txt.tsx` | content export | L | Console export handler |
| `llms-full[.]txt.tsx` | content export | L | Console export handler |
| `llms.txt.tsx` | content export | L | Console export handler |
| `llms[.]txt.tsx` | content export | L | Console export handler |
| `pricing[.]md.tsx` | content export | L | Console export handler |
| `robots[.]txt.tsx` | content export | L | Console export handler |
| `setup[.]md.tsx` | content export | L | Console export handler |
| `sitemap[.]xml.tsx` | content export | L | Console export handler |
