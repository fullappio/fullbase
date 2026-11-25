# Console Cloud/self-hosted parity

Concrete gap plan for every Console surface that is Cloud-only, frontend-only,
or gated by the self-hosted profile. It builds on
[`console-ui-coverage.md`](console-ui-coverage.md) and
[`console-api-coverage.md`](console-api-coverage.md), and turns their
inventory into per-family decisions: what happens on a self-hosted
deployment today, what the correct gate is, whether the Rust Worker can serve
the API, and what would have to exist before the surface can ship.

- **Snapshot:** 2026-11-24T23:30Z, `HEAD 124ce5c508e8`. The Worker and Console
  trees were being edited by other processes while this plan was written;
  counts and paths describe this snapshot. Re-run the checks in section 10
  before using a line as stable.
- **Inputs:** [`console-ui-coverage.md`](console-ui-coverage.md) (snapshot
  `HEAD 9ec63348e2`), [`console-api-coverage.md`](console-api-coverage.md)
  (snapshot `HEAD a53272a8f3`), and [`api-mapping.md`](api-mapping.md).
- **Not run:** Bun is not installed (`bun: not installed`) and
  `apps/console/node_modules` is absent. The Console was not built, served or
  opened in a browser. This is static source analysis plus the route tables in
  the two audits. Node 24 is available, which is why the test plan uses a
  Node-only static checker as its no-Bun fallback.
- **This task changed no code, config, RFC or existing document.** This file is
  the only artifact.
- **No secrets:** no token, key, cookie or environment value is reproduced.

## 1. How to read this plan

### 1.1 The four layers that decide whether a surface is reachable

A Console screen can be stopped at four points. A real parity fix uses the
first three; the fourth is a safety net, never the UX.

| Layer | Mechanism | Files | What it can stop |
|---|---|---|---|
| Profile | `isCloudProfile()` | `apps/console/src/lib/console-profiles.ts` | A Cloud product on a self-hosted deployment |
| Feature | `getActiveProfileFeatures().<flag>` | same file, feature table | A product that is optional on Cloud too, or off by default in both profiles |
| Route access | `SelfHostedRouteRedirect`, `redirectIfMarketingDisabled` | `components/global/auth/SelfHostedRouteRedirect.tsx`, `lib/self-hosted-route-access.ts`, `lib/marketing/marketing-route-guard.ts` | Marketing, docs and legacy paths that are outside the self-hosted console |
| API | Worker dispatch, 404 JSON | `crates/fullboard/worker/src/lib.rs`, `http::route_not_found()` | Any request that still gets through; response is `404 general_route_not_found` |

### 1.2 The rule this plan applies

**A component-level "unavailable" screen is not a guard.** TanStack starts
child loaders even when a parent `beforeLoad` returns normally. Only a thrown
`redirect` or `notFound` stops the chain. This is the root cause of the largest
family in this report (C1): the dedicated database layouts render
`DatabaseTypeUnavailable` on self-hosted, but every child loader still calls the
Cloud managed-database API first.

Correct patterns, in order of preference:

1. `beforeLoad` throws `redirect` to a safe parent, before any loader runs.
2. `beforeLoad` throws `notFound()` for protocol pages that must not exist on
   self-hosted (OAuth2 consent, affiliate short links).
3. A loader checks the profile as its first statement and throws before any
   `ensureQueryData` / `fetchQuery`.
4. A query option is `enabled: isCloudProfile() && ...`, so a shared component
   can stay mounted without firing the request.

Do not rely on `isCloudProfile()` inside a component `return` branch, a
`useEffect`, or a click handler.

### 1.3 Family model

A **family** is one product surface with one guard decision and one Worker
disposition. It may contain several route sources. Three classes are used:

- **Cloud-only**: the API exists only in Appwrite Cloud, not in this
  repository's PHP reference or the Worker. The UI must not call it on
  self-hosted.
- **Frontend-only**: the route is served by the Console itself (marketing,
  docs, previews) and has no Worker contract. The question is whether it
  belongs in a self-hosted build at all.
- **Feature-gated**: the route is wired to a Worker route but the feature is
  off by default in one or both profiles. These are a subset of the 241 wired
  routes, not additional sources.

## 2. Family counts

The 512 route sources reconcile as follows. This repeats the
[`console-ui-coverage.md`](console-ui-coverage.md) totals and adds the family
grouping used below.

| Class | Families | Route sources | Notes |
|---|---:|---:|---|
| Cloud-only | 20 | 143 | 31.0% of the 462 UI sources; all call a Cloud control-plane service |
| Frontend-only | 5 | 77 | Marketing, docs, debug previews, internal previews, misc |
| Non-UI handlers | 1 | 50 | 30 `_api/**` plus 20 content/export handlers; no Worker contract |
| Wired product routes | - | 241 | The usable Console surface; not the subject of this plan |
| Missing placeholder | - | 1 | `/projects/$projectId/advisor` |
| **Total** | **31** | **512** | 143 + 77 + 50 + 241 + 1; the 25 feature-gated sources are inside the 241, their 5 families inside the 31 |

The 241 wired sources include the 25 feature-gated sources from the S1-S5
records: those routes exist and dispatch, but the feature is off in one or both
profiles. They are counted once, in the 241, not again in the 143. Native MongoDB
is a zero-route surface and is covered in the feature matrix (5.1), not counted
as a route family. C1b is a behavior variant of C1 (the DocumentsDB/VectorsDB
`$dbKind` routes), not a 21st family, so it adds no sources to the 143.

Of the 1,565 Console API call sites in
[`console-api-coverage.md`](console-api-coverage.md), 1,011 are served and 554
are frontend-only. The 554 are the API-side mirror of the 143 Cloud-only routes
and the Cloud-only branches of wired screens. They cannot be implemented from
this repository's PHP reference. Cloud-only branches inside wired screens that
do not get their own family are: project add-ons/status and console
regions/plans/suggestions (`projects` 21, `console` 8), dedicated-database
migrations inside TablesDB (4), the sites analytics toggle (2), and the
cross-cutting account/growth calls `manager` (12), `zero` (2) and `growth` (1).
They inherit the profile/feature gate of their host screen; the audit should
keep them listed as frontend-only call sites, not as route families.

### 2.1 Master inventory

`At HEAD` codes: **G** guarded before loaders, **P** partial (some routes
guarded, one or more not), **U** unguarded, **S** unavailable screen renders but
loaders still run, **N/A** not applicable.

| ID | Family | Class | Sources | At HEAD | Worker API | Disposition |
|---|---|---|---:|---|---|---|
| C1 | Dedicated PostgreSQL/MySQL | Cloud-only | 49 | S | No | Guard now; implement later |
| C2 | AI agent (org, project, legacy, callbacks) | Cloud-only | 29 | P | No | Guard now; implement later |
| C3 | Organization apps/distribution | Cloud-only | 11 | G | No | Keep gated; out of scope |
| C4 | Organization domains + DNS | Cloud-only | 9 | G | Partial | Keep gated; out of scope |
| C5 | Organization billing/compliance/support | Cloud-only | 6 | G | No | Keep gated; out of scope |
| C6 | Account billing/affiliates/applications | Cloud-only | 5 | G | No | Keep gated; out of scope |
| C7 | Project analytics | Cloud-only | 5 | G | No | Keep gated; out of scope |
| C8 | Database backups/PITR/specifications | Cloud-only | 5 | P | No | Guard now; out of scope |
| C9 | Organization marketplace | Cloud-only | 4 | G | No | Keep gated; out of scope |
| C10 | Project firewall/WAF | Cloud-only | 4 | G | No | Keep gated; WAF later |
| C11 | Project OAuth2 server | Cloud-only | 3 | G | Partial | Keep gated; later |
| C12 | Project distribution/stores | Cloud-only | 3 | G | No | Keep gated; out of scope |
| C13 | Auth OAuth2 consent/device | Cloud-only | 2 | U | No | Guard now |
| C14 | Upgrade | Cloud-only | 1 | G | No | Keep gated |
| C15 | Education join | Cloud-only | 1 | G | No | Keep gated |
| C16 | Project activity | Cloud-only | 1 | G | No | Keep gated; activity later |
| C17 | Project agents | Cloud-only | 1 | P | No | Guard now |
| C18 | Project environments | Cloud-only | 1 | U | No | Guard now |
| C19 | User/team activity | Cloud-only | 2 | G | No | Keep gated; activity later |
| C20 | Affiliate short link | Cloud-only | 1 | U | No | Guard now |
| F1 | Marketing site | Frontend-only | 42 | G | N/A | Not for self-hosted |
| F2 | Docs | Frontend-only | 8 | G | N/A | Not for self-hosted |
| F3 | Debug previews | Frontend-only | 19 | U | N/A | Quarantine in dev builds |
| F4 | Internal previews | Frontend-only | 3 | U | N/A | Quarantine in dev builds |
| F5 | Misc frontend (init, sales, app, scaffold, imagine) | Frontend-only | 5 | P | N/A | Guard or remove |
| S1 | Monitors/alerts | Feature-gated | 3 | G | Partial | Later |
| S2 | Reviews | Feature-gated | 6 | G | Partial | Later |
| S3 | Videos | Feature-gated | 14 | G | Partial | Later |
| S4 | Account notifications | Feature-gated | 1 | G | Yes | Enable later |
| S5 | Organization partners/API keys | Feature-gated | 1 | G | Yes | Enable later |
| L1 | Local SSR/content handlers | Non-UI | 50 | N/A | N/A | Console server only |

## 3. Cloud-only family records

Each record answers the five questions required by this plan: routes, current
self-hosted behavior, correct gate, Worker capability, and what shipping it
would require. C1b uses the product database routes
(`databases.$dbKind.$databaseId.*`), not C1's dedicated routes, and adds no
sources to the 143; it is a behavior variant, not a separate family count.

### C1. Dedicated PostgreSQL/MySQL (49 sources)

**Routes.** `projects.$projectId.databases.postgres.*` (26) and
`...databases.mysql.*` (23), plus `...databases.index` entry points.

**Current behavior on self-hosted.** The two layouts
`routes/_public/projects.$projectId.databases.postgres.$databaseId.tsx` and
`...mysql.$databaseId.tsx` return early from `beforeLoad` when
`!isCloudProfile()` and render `DatabaseTypeUnavailable` from the component.
That looks correct, but it is not a guard: the child loaders still run. On a
direct deep link such as `.../mysql/db/sql`, `mysql-tab-route-loader.ts` calls
`ensureQueryData(mysqlDatabaseQueryOptions(...))`, which has
`enabled: !!projectId && !!databaseId` and therefore fires
`GET` on the dedicated MySQL service. The Worker has no such route and answers
`404 general_route_not_found`; the loader throws before the unavailable screen
can paint. The user sees an error route, not the intended explanation. The
same pattern exists in `postgres-tab-route-loader.ts`, in the children that
prefetch the database (`index`, `sql`, `connections`, `monitor`, `roles`,
`visualizer`, most `settings/*` and `tables/*` children), and in
`databases.mysql.$databaseId.index.tsx` /
`postgres.$databaseId.index.tsx`. The feature-gated `backups` child redirects
before its fetch, so it fails closed, but it still lands inside the same
blocked layout.

**Correct gate.** In both layouts, replace the early `return` with:

```ts
beforeLoad: ({ params }) => {
  if (!isCloudProfile()) {
    throw redirect({
      to: '/projects/$projectId/databases',
      params: { projectId: params.projectId },
      replace: true,
    })
  }
}
```

Keep `DatabaseTypeUnavailable` for Cloud-only cases that are real product
states (plan does not include dedicated compute, region unsupported), not for
the self-hosted profile. Add `enabled: isCloudProfile() && ...` to
`mysqlDatabaseQueryOptions`, `postgresDatabaseQueryOptions`,
`mysqlDatabaseCredentialsQueryOptions`, `mysqlActiveConnectionsQueryOptions`
and the Postgres equivalents as a second line of defense for shared components.
Do not let `MysqlShell` / `PostgresShell` render their navigation on a
self-hosted profile.

**Worker capability.** No. `crates/fullboard/worker/src/lib.rs` has no
`/v1/databases/mysql` or `/v1/databases/postgres` arm; `console-api-coverage.md`
classifies `postgresql` (31 call sites) and `mysql` (25) as frontend-only.

**Requirement.** A managed-database control plane: provisioning, regions,
compute tiers, credentials, connection pooling, replication, PITR, backups and
metrics, plus the plan/region APIs the wizard reads. This is a Cloud service,
not a Worker module. Out of scope for self-hosted parity. The correct
self-hosted outcome is a redirect to the databases list, not a product screen.

### C1b. DocumentsDB and VectorsDB product kinds (no extra sources)

These are not additional route sources: the same
`projects.$projectId.databases.$dbKind.$databaseId.*` routes serve them, with
`dbKind=documentsdb|vectorsdb`. They are a separate Cloud-only behavior inside
the 45 wired database routes.

**Current behavior on self-hosted.**
`lib/database-routes.ts::isProductDatabaseRouteKindEnabled` returns true for
TablesDB and `isCloudProfile()` for DocumentsDB/VectorsDB. The product
database layout `routes/_public/projects.$projectId.databases.$dbKind.$databaseId.tsx`
runs `databaseQueryOptions` and `dedicatedDatabasesQueryOptions` before it
reaches the `DatabaseTypeUnavailable` branch (around line 229). Child loaders
can still run. Direct URLs such as
`/projects/p/databases/vectorsdb/db/tables/t/rows` therefore load an
unavailable screen only after firing queries and possibly a child loader. The
database index correctly skips the product prefetch on self-hosted, and the
create wizard marks these types `comingSoon` (7.1 row 13), but the URL tree is
not blocked.

**Correct gate.** Check `$dbKind` in `beforeLoad` of the product database
layout: when `!isCloudProfile()` and the kind is `documentsdb` or `vectorsdb`,
throw `redirect` to `/projects/$projectId/databases` before any query or child
loader. Add the same `enabled: isCloudProfile()` guard to
`productDatabasesQueryOptions` and `databaseQueryOptions` for those kinds.

**Worker capability.** Yes, for Cloud. The Worker serves TablesDB,
DocumentsDB and VectorsDB routes; the gap is the self-hosted product decision,
not API coverage. The Worker does not need a new route.

**Requirement.** None. Self-hosted supports TablesDB only; the correct outcome
is a redirect. If DocumentsDB/VectorsDB are ever wanted on self-hosted, the
profile gate and the product list filters are the only changes needed, because
the Worker already dispatches them. That decision is out of scope here.

### C2. AI agent (29 sources)

**Routes.** 14 under `_public/agent.*` and `_public/assistant.tsx`, 12 under
`_public/organizations.$orgId.agent.*`, 1 project route `...agents.tsx`, and 2
MCP callbacks under `_auth/*.mcp.callback.tsx`.

**Current behavior on self-hosted.** The organization layout
`routes/_public/organizations.$orgId.agent.tsx` checks
`getActiveProfileFeatures().agent` in a `loader` and redirects to the
organization overview when the flag is off. The canonical self-hosted profile
has `agent: false`, so the normal path is blocked. The gate is incomplete in
three ways:

- It checks only the feature, not `isCloudProfile()`. The debug menu can set
  `agent: true` on a self-hosted profile, and the screen then calls
  `/v1/agent/**`, which the Worker does not serve.
- `lib/console-access-checks.ts::canShowAgentMcpConnectCta` has no profile
  check, so project agents (`C17`) can expose a connect CTA under the same
  debug override.
- `_auth/agent.mcp.callback.tsx` has no guard at all. It only posts a message
  and redirects, but it is a Cloud-only callback surface and should not resolve
  on a self-hosted build.

**Correct gate.** `isCloudProfile() && getActiveProfileFeatures().agent` in a
`beforeLoad` on the organization agent layout, checked before the
conversation/model prefetches. Keep the legacy `/agent` redirect. For the two
MCP callbacks, `beforeLoad` should throw `notFound()` when
`!isCloudProfile()`. `canShowAgentMcpConnectCta` should require the profile too,
so every caller inherits the gate.

**Worker capability.** No. `console-api-coverage.md` counts 67 frontend-only
agent call sites; the Worker has no `/v1/agent` module.

**Requirement.** An agent runtime: conversation store, model providers, MCP
registry, memory, automations, usage metering, and consent/approval plumbing.
This is a product of its own. Out of scope; the correct self-hosted outcome is
that the route does not exist.

### C3. Organization apps/distribution (11 sources)

**Routes.** `_public/organizations.$orgId.apps.tsx`, `apps.index.tsx`,
`apps.$appId.tsx`, and the eight `apps.$appId.*` tabs other than support
(branding, index, installations, keys, legal, oauth, secrets, settings).

**Current behavior on self-hosted.** The parent route
`routes/_public/organizations.$orgId.apps.tsx` has a `beforeLoad` that
redirects to the organization overview when `!isCloudProfile()`. Child loaders
never start. This is a correct guard. The one exception in the family is
`apps.$appId.support.tsx`, which is also billing-gated; it is unreachable
because the parent redirects first.

**Correct gate.** Keep `isCloudProfile()` on the parent. Do not move it into
the component.

**Worker capability.** No. `apps` is 59 frontend-only call sites in
`console-api-coverage.md`; there is no `/v1/apps` arm.

**Requirement.** App distribution, signing, installation tokens, branding
assets and marketplace review. External service; out of scope.

### C4. Organization domains + DNS (9 sources)

**Routes.** `_public/organizations.$orgId.domains.tsx` plus `index`,
`$domainId`, `$domainId.index`, `$domainId.settings`, `buy`, `transfer-in`,
`continue`, and the top-level `domains.continue.tsx`.

**Current behavior on self-hosted.** The parent calls
`canAccessOrganizationDomains` (`lib/console-rbac-loader.ts`), which returns
`false` when `!isCloudProfile()` before it resolves organization access. The
redirect to `/organizations/$orgId` happens in `beforeLoad`, so child loaders
do not run. `domains.buy.tsx` and `domains.transfer-in.tsx` also check
`isCloudProfile()` directly, and `domains.continue.tsx` now checks it too. This
is correct at this HEAD.

**Doc delta.** `console-ui-coverage.md` §4.3 lists `/domains/continue` as
unguarded and §5 row 2 calls it a top gap. The current file
`apps/console/src/routes/domains.continue.tsx` has a `beforeLoad` guard that
redirects to `/account`. Treat that audit row as stale, not as work to do.

**Correct gate.** Keep `isCloudProfile()` in
`canAccessOrganizationDomains` and in the two wizard routes. The project custom
domains page is different: it uses the Worker-served proxy rules and must stay
available. Only its organization-domain lookup is Cloud-only (see 7.1 row 20).

**Worker capability.** Partial. The Worker serves project proxy rules
(`crates/fullboard/worker/src/project/proxy.rs`, `/v1/proxy/rules`) and site
and function custom domains through that model. It has no registrar, DNS
purchase, transfer or renewal routes; `domains` is 107 frontend-only call sites
in `console-api-coverage.md`.

**Requirement.** A registrar/DNS integration (search, price, checkout, transfer,
nameservers, DNS records, renewal) plus billing. External service; out of scope.
Self-hosted users manage DNS at their own provider. Keep project proxy domains;
hide the organization domain section.

### C5. Organization billing/compliance/support (6 sources)

**Routes.** `organizations.$orgId.billing.tsx`,
`settings.billing.tsx`, `settings.compliance.tsx`, `support.tsx`,
`apps.$appId.support.tsx`, `settings.oauth-apps.tsx`.

**Current behavior on self-hosted.** `billing`, `settings.billing` and
`support` check `features.billing` in `beforeLoad`; `settings.compliance`
checks `features.compliance`; `settings.oauth-apps` checks
`isCloudProfile()`. All redirect to the organization overview or settings
before loaders run. `apps.$appId.support` has no own guard; it is protected by
the `apps` parent's `isCloudProfile()` guard from C3. Correct at this HEAD.

**Correct gate.** Keep the feature checks. `settings.oauth-apps` should keep
the profile check because it is a Cloud OAuth-app registration surface with no
PHP reference.

**Worker capability.** No. Billing is 86 frontend-only organization call sites;
compliance documents and support ticketing have no Worker module.

**Requirement.** Stripe or equivalent, invoice/credit/add-on ledger, tax and
compliance document generation, support ticketing. External services; out of
scope. A self-hosted deployment bills outside the Console.

### C6. Account billing/affiliates/applications (5 sources)

**Routes.** `account.affiliates.tsx`, `account.applications.tsx`,
`account.billing-addresses.tsx`, `account.payment-methods.tsx`,
`account.payments.tsx`.

**Current behavior on self-hosted.** The first four check the matching feature
(`affiliates`, `accountApplications`, `billing`) in `beforeLoad` and redirect to
`/account`. `account.payments.tsx` unconditionally redirects to
`/account/payment-methods`, which then redirects to `/account` when billing is
off. The end state is correct, but the double hop is unnecessary and shows a
billing URL in history on a deployment that has no billing. Low severity.

**Correct gate.** Add the `billing` check to `account.payments.tsx` before its
redirect, or make it a direct `notFound()`. Keep the other four checks.

**Worker capability.** No. Account billing, affiliates and OAuth2 consents are
frontend-only in `console-api-coverage.md`.

**Requirement.** Billing/affiliate/consent services. Out of scope.

### C7. Project analytics (5 sources)

**Routes.** `projects.$projectId.analytics.tsx` plus `$propertyId`,
`$propertyId.index`, `$propertyId.settings`, `add`.

**Current behavior on self-hosted.** The parent checks
`features.analytics` in `beforeLoad` and redirects to the project overview.
`analytics: false` in both profiles today, so the screen is hidden even on
Cloud. Correct gate.

**Correct gate.** Keep the feature check. Do not add a profile check until the
product is generally enabled; when it is, add `isCloudProfile()` because the
data service is Cloud-only.

**Worker capability.** No. `analytics` is 23 frontend-only call sites; there is
no event ingestion or query module in the Worker.

**Requirement.** An analytics event store, property management, ingestion SDK,
query API and retention. Out of scope; a self-hosted deployment can use its own
analytics stack.

### C8. Database backups/PITR/specifications (5 sources)

**Routes.** `databases.$dbKind.$databaseId.backups.tsx`,
`...collections.$collectionId.backups.tsx`,
`...tables.$tableId.backups.tsx`,
`...settings.replication.tsx`, `...settings.specification.tsx`.

**Current behavior on self-hosted.** Mostly guarded, with one real hole:

- `backups.tsx` checks `features.databaseBackups` in `beforeLoad` and redirects
  to the database root. Correct.
- `settings.specification.tsx` checks `features.databaseSpecifications` in its
  loader and redirects to settings. The check runs before the specification
  query, so no Cloud call. Correct.
- The table/collection `backups.tsx` routes call
  `throwRedirectCollectionsDbFromTablesChild` /
  `throwRedirectTablesDbFromCollectionsChild`. For `backups` the helper treats
  it as a database-level tab and redirects to
  `.../$databaseId/backups`, which is the guarded route above. These two are
  safe.
- `settings.replication.tsx` has **no** profile or feature check. Its loader
  calls `databaseQueryOptions`, then `dedicatedDatabaseByIdQueryOptions`, then
  `canConfigureDedicatedReplication`. On self-hosted the second call is a
  Cloud API and 404s before the redirect can happen.

**Correct gate.** For `replication`, add a `beforeLoad`:
`if (!isCloudProfile() || !features.databaseSpecifications) redirect(settings)`.
Do not fetch `dedicatedDatabaseByIdQueryOptions` before the profile check. The
backup routes need no change; they already converge on the guarded
database-level route.

**Worker capability.** No. There is no backup/archive/PITR module in the
Worker. `backups` is 16 frontend-only call sites.

**Requirement.** A backup service, object storage for archives, retention
policy, PITR journal and restore orchestration, plus the dedicated database
control plane from C1. Out of scope. Self-hosted backups are operational
(see [`backup-restore.md`](backup-restore.md)), not per-project UI.

### C9. Organization marketplace (4 sources)

**Routes.** `organizations.$orgId.marketplace.tsx` plus `index` and
`$appId.index`; the share hop `_public/marketplace.$appId.tsx` is a separate
entry point.

**Current behavior on self-hosted.** The organization parent checks
`isCloudProfile()` in `beforeLoad` and redirects. The share hop does **not**
check the profile before its `beforeLoad` prefetches
`organizationAppQueryOptions`; see 7.1 row 11.

**Correct gate.** Keep the parent guard. Add `isCloudProfile()` as the first
statement of the share hop, before the prefetch and before account resolution.

**Worker capability.** No. There is no marketplace route or catalog in the
Worker.

**Requirement.** A marketplace catalog, app review/publishing pipeline,
installation model and billing. Out of scope.

### C10. Project firewall/WAF (4 sources)

**Routes.** `projects.$projectId.firewall.tsx` plus `create` and `index`;
`projects.$projectId.settings.firewall.tsx`.

**Current behavior on self-hosted.** The firewall layout and the settings
firewall route both check `isCloudProfile()` in `beforeLoad` and redirect to
the project overview or settings. The function and site firewall tabs
(`functions.$functionId.firewall.tsx`, `sites.$siteId.firewall.tsx`) are wired
routes, but `functions/Layout.tsx` and `sites/Layout.tsx` hide the tab on
self-hosted via `isCloudProfile()`. Correct at this HEAD.

**Correct gate.** Keep the profile checks. If the function/site firewall tabs
ever gain their own loaders, add the same guard there rather than relying only
on the layout.

**Worker capability.** No. There is no WAF rule engine in the Worker;
`console-api-coverage.md` counts 18 frontend-only WAF call sites. The edge
platform can express firewall rules, but the Console contract
(rules, attack mode, schedules, analytics) is a Cloud service.

**Requirement.** A WAF policy engine, rule storage, edge enforcement, attack
analytics and bypass management. Out of scope for now; a later Cloudflare
Ruleset integration is possible but is a new product, not a port.

### C11. Project OAuth2 server (3 sources)

**Routes.** `projects.$projectId.auth.oauth2-server.tsx`, `.apps.tsx`,
`.settings.tsx` (legacy redirect).

**Current behavior on self-hosted.**
`lib/console-access-checks.ts::canShowProjectOAuth2Server` returns
`isCloudProfile() && canShowAuthSecuritySettings(...)`.
`lib/console-rbac-loader.ts::canAccessProjectOAuth2Server` delegates to it.
The index route only runs the check when the pathname is exactly the index,
`apps` runs it in its own loader, and `settings` is a pure redirect. Correct
for the three routes.

**Correct gate.** Keep `isCloudProfile()` inside
`canShowProjectOAuth2Server` and keep the per-route
`canAccessProjectOAuth2Server` calls. Do not move the check to the tab or the
component; the route loader is what keeps the Cloud API from being called.

**Worker capability.** Partial, and the partial is easy to misread. The Worker
serves `GET /v1/project/oauth2` and `PATCH /v1/project/oauth2/:id`
(`crates/fullboard/worker/src/project/oauth2.rs`). Those are **project identity
provider credentials** (GitHub/Google/etc.), not an OAuth2 authorization
server; the PHP reference's `Projects/Http/Projects/OAuth2/Update.php` is the
same backwards-compatibility provider route, not a server config. The
Console's "OAuth2 server" screen calls
`sdk.forProject().project.updateOAuth2Server(...)` and
`sdk.forProject().apps.*`, which have no Worker route and no PHP reference.

**Requirement.** If this is ever wanted on self-hosted, the Worker needs an
OAuth2 provider implementation: client apps, secrets, redirect URIs, grants,
PAR, device flow, token introspection and revocation, plus consent UI. That is
a large security-sensitive surface. Out of scope; keep the profile gate.

### C12. Project distribution/stores (3 sources)

**Routes.** `projects.$projectId.stores.tsx`, `.index.tsx`,
`.$appId.index.tsx`.

**Current behavior on self-hosted.** The layout
`routes/_public/projects.$projectId.stores.tsx` now has a `beforeLoad` that
redirects to the project overview when `!isCloudProfile()`. The sidebar marks
Distribution as `comingSoon`, so it is hidden outside debug mode. Correct at
this HEAD.

**Doc delta.** `console-ui-coverage.md` §4.3 and §5 row 1 say there is no cloud
gate and the route is directly addressable. That was true at `9ec63348e2`; the
current layout has the guard. Update the audit on its next refresh.

**Correct gate.** Keep `isCloudProfile()` in the layout `beforeLoad`; the two
child routes inherit it. Do not replace it with a `comingSoon` sidebar flag,
which only hides the link and leaves the URL reachable.

**Worker capability.** No. There is no app distribution API.

**Requirement.** Same as C3: build/sign/publish pipeline and store metadata.
Out of scope.

### C13. Auth OAuth2 consent/device (2 sources)

**Routes.** `_auth/oauth2.consent.tsx`, `_auth/oauth2.device.tsx`.

**Current behavior on self-hosted.** No profile guard. Consent is in
`isOptionalAuthPage` (`RequireAuth.tsx`), so a guest can reach it; device is
not, so a guest is sent to sign-in but a signed-in user still reaches it. The
consent page calls `sdk.forConsole.oauth2.createPAR` / `authorize` /
`createGrant`; the device page calls `sdk.forConsole.oauth2.createGrant`.
These are Cloud OAuth2 provider-server endpoints. On self-hosted the pages
load, then fail when the user submits or when the effect runs. This is a
protocol surface, not a navigable Console screen, so a redirect to the account
page is the wrong UX.

**Correct gate.** In each route's `beforeLoad`, when `!isCloudProfile()`,
throw `notFound()`. Do not render a consent form for a server that does not
exist. If a future self-hosted OAuth2 provider is implemented (C11), replace
the `notFound()` with the real feature gate.

**Worker capability.** No. The `oauth2` service is 21 frontend-only call
sites; the Worker only has account OAuth2 *client* flows
(`crates/fullboard/worker/src/account/oauth2.rs`) and the project provider
credential routes from C11.

**Requirement.** Same provider-server implementation as C11, plus grant/PAR
storage and consent UI. Out of scope.

### C14. Upgrade (1 source)

**Routes.** `_public/upgrade.tsx`.

**Current behavior on self-hosted.** `beforeLoad` checks `features.billing`
and redirects to `/`. Correct.

**Correct gate.** Keep the `features.billing` check in `beforeLoad`; there is
no separate profile check because billing is the only reason this route exists.

**Worker capability.** No. Billing flow.

**Requirement.** Billing. Out of scope.

### C15. Education join (1 source)

**Routes.** `_auth/education.join.tsx`.

**Current behavior on self-hosted.** `beforeLoad` checks `isCloudProfile()`
and redirects to `/`. Correct.

**Correct gate.** Keep the `isCloudProfile()` check in `beforeLoad`; this is a
Cloud program enrollment flow, not a console screen.

**Worker capability.** No education service.

**Requirement.** Education program enrollment and eligibility. Out of scope.

### C16. Project activity (1 source)

**Routes.** `_public/projects.$projectId.activity.tsx`.

**Current behavior on self-hosted.** `beforeLoad` checks
`features.activity` (false on self-hosted) and redirects to the project
overview. `canAccessProjectActivity` only checks the org role scope, not the
feature, so the route-level check is the one that matters. Correct today, but
fragile: any new caller of `canAccessProjectActivity` would not inherit the
feature gate.

**Correct gate.** Move the `features.activity` condition into
`canAccessProjectActivity` (and keep the route check), so the helper cannot be
reused without the feature gate.

**Worker capability.** No. `activities` is 3 frontend-only call sites; there is
no audit/activity feed API.

**Requirement.** An append-only audit event store with query, retention and
resource filters. Could be built later; it is a real feature, not a port.

### C17. Project agents (1 source)

**Routes.** `_public/projects.$projectId.agents.tsx`.

**Current behavior on self-hosted.** The loader requires
`loadDebugOverrides().showProjectAgents` and
`canAccessProjectAgentConnect(queryClient, projectId)`. The latter delegates to
`canShowAgentMcpConnectCta`, which only checks org roles. On self-hosted,
`orgRoles` is false, so `FULL_ACCESS` is returned; enabling the debug override
makes the MCP connect screen reachable. That screen does not call the agent
API directly, but it is a Cloud-only product surface and the profile gate is
missing. The canonical profile hides it, so this is a debug-only leak.

**Correct gate.** Add `isCloudProfile()` to the route loader (before the debug
check) and to `canShowAgentMcpConnectCta`. Prefer `beforeLoad` over `loader`.

**Worker capability.** No. Same agent service as C2.

**Requirement.** Agent service. Out of scope.

### C18. Project environments (1 source)

**Routes.** `_public/projects.$projectId.environments.create.tsx`.

**Current behavior on self-hosted.** No `beforeLoad`, no loader check. The
route renders `CreateEnvironmentWizardView`, which submits
`POST /v1/project/environments` through
`lib/appwrite/project-environments.ts`. The Worker has no such route; the
submit fails with `404 general_route_not_found`. The project list filters
`parentId` out when `projectEnvironments` is false, so the created record would
not even appear if the call succeeded. This is the clearest unguarded Cloud-only
route in the Console.

**Correct gate.** `beforeLoad`:
`if (!isCloudProfile() || !getActiveProfileFeatures().projectEnvironments) throw redirect({ to: '/projects/$projectId/overview', ... })`.
This is enough because the route has no children.

**Worker capability.** No. `projectEnvironments` is forced off on
self-hosted in `applyCloudOnlyFeatureGates`, and the Worker has no environments
API. The project model may accept a `parentId`, but there is no environment
lifecycle, resource copy or environment-scoped routing.

**Requirement.** A project hierarchy API (create/list/rename/delete
environment, copy resources, environment-scoped keys and sessions) plus
Worker support. Out of scope; currently a Cloud-only feature with no PHP
reference.

### C19. User/team activity (2 sources)

**Routes.** `_public/projects.$projectId.auth.users.$userId.activity.tsx`,
`...auth.teams.$teamId.activity.tsx`.

**Current behavior on self-hosted.** Both check `features.activity` in
`beforeLoad` and redirect to the detail page. Correct.

**Correct gate.** Keep the `features.activity` checks in both `beforeLoad`s.
If `canAccessProjectActivity` is reused for these routes later, move the
feature condition into the helper so the gate cannot be lost.

**Worker capability.** No activity feed API (same as C16).

**Requirement.** Audit event store. Later.

### C20. Affiliate short link (1 source)

**Routes.** `i.$linkId.tsx` (top-level, outside the Console area).

**Current behavior on self-hosted.** The route has a server `GET` handler and
a `beforeLoad` that both 302 to `buildAffiliateApiInviteUrl(linkId)`, which
points at the Cloud affiliate API. There is no `isCloudProfile()` check.
`SelfHostedRouteRedirect` does not allow `/i/*`, so a browser navigation is
redirected to `/sign-in` after hydration, but the server response is already a
302 to Cloud. A crawler, a link preview or a direct request leaves the
self-hosted deployment and lands on a Cloud endpoint that does not know the
link. This is both a broken flow and an attribution leak.

**Correct gate.** In both the server handler and `beforeLoad`, return `404`
when `!isCloudProfile()` (or redirect to `/sign-up` if product wants a soft
landing, but never to the Cloud API). The affiliate program is Cloud-only
(`affiliates`, 13 frontend-only call sites).

**Worker capability.** No affiliate service.

**Requirement.** Affiliate link records, click attribution and rewards.
Out of scope.

## 4. Frontend-only family records

### F1. Marketing site (42 sources)

**Routes.** `_marketing/**` (37 pages plus 5 generator routes), including
`home`, `pricing`, `blog`, `changelog`, `integrations`, `products`,
`alternative-to`, `enterprise`, `startups` and legal pages.

**Current behavior on self-hosted.** `_marketing.tsx` calls
`redirectIfMarketingDisabled` in `beforeLoad`; `features.marketing` is false,
so it redirects to `/`. A boot script (`MARKETING_DISABLED_BOOT_SCRIPT`) covers
a debug localStorage override before hydration. `/` itself is excluded so the
root can route guests to sign-in. Correct.

**Correct gate.** Keep the `beforeLoad` guard and the boot script. Do not move
the check to a client-only effect; SSR would emit marketing HTML on a
self-hosted host.

**Worker capability.** N/A. The Worker never serves UI; it only redirects a
fixed console path set (`crates/fullboard/worker/src/console/redirects.rs`).
The marketing site belongs on appwrite.io.

**Requirement.** None. Self-hosted should not ship marketing pages.

### F2. Docs (8 sources)

**Routes.** `docs.tsx`, `docs/index`, `docs/$`, `docs/quick-starts`,
`docs/references/*`, `docs/tutorials`, `docs/partners.index`.

**Current behavior on self-hosted.** `docs.tsx` calls
`redirectIfMarketingDisabled`; `partners.index` additionally calls
`shouldBlockPartnersDocs()` (`partnersDocs` is false in both profiles). Correct.

**Correct gate.** Keep both guards. The docs site is static content served by
the Console server.

**Worker capability.** N/A.

**Requirement.** None for self-hosted.

### F3. Debug previews (19 sources)

**Routes.** `_public/debug.*.tsx` (sign-in, sign-up, MFA, recovery, reset,
verify-email, magic-url, OAuth2, OAuth2 relay, impersonation, error, education
join/plan, join invite, org setup, sites auth, code editor, community share,
authorize contributor).

**Current behavior on self-hosted.** No feature or profile gate. They render
in production, and `isSelfHostedAllowedPath` explicitly allows `/debug/*`.
Several are fake auth screens that accept input and show "Preview only"
toasts; they do not call the API, but they are indistinguishable from real
auth pages to a user who lands on them.

**Correct gate.** Put all 19 behind a build/runtime flag that defaults off in
production, for example `VITE_CONSOLE_DEBUG_PREVIEWS=true`, or
`import.meta.env.DEV`. Remove `/debug` from the self-hosted allowlist unless
the flag is on. The debug menu itself can stay; it is developer tooling inside
the authenticated Console.

**Worker capability.** N/A.

**Requirement.** None; this is a build hygiene fix.

### F4. Internal previews (3 sources)

**Routes.** `_public/blocks.tsx`, `_public/cache.tsx`, `_public/comps.tsx`.

**Current behavior on self-hosted.** `blocks` and `cache` require
`RequireAuth`; `comps` does not. None has a feature or profile gate. `blocks`
is in `CONSOLE_AREA_PREFIXES`, so it is allowed on self-hosted; `cache` and
`comps` are redirected by `SelfHostedRouteRedirect` after hydration. On Cloud
all three are reachable to signed-in users.

**Correct gate.** Same dev-only flag as F3, or remove them from the production
route tree. These are component/cache preview harnesses, not product screens.

**Worker capability.** N/A.

**Requirement.** None.

### F5. Misc frontend (5 sources)

| Route | Current behavior | Correct gate |
|---|---|---|
| `_public/init.tsx` | `isInitSurfaceEnabled()` (`features.init`, false self-hosted) redirects to `/` | Keep |
| `_public/sales.tsx` | Auth-gated local wizard; no `features.billing` check | Add `features.billing` guard; the wizard is a Cloud sales path |
| `_public/app.tsx` | Legacy redirect to `/` | Keep |
| `_protected/example-protected-route.tsx` | Scaffold, no `RequireAuth` | Remove from production |
| `_public/projects.$projectId.imagine.tsx` | Mock data and external images, no nav link, no guard | Remove or gate behind a preview flag |

**Worker capability.** N/A.

**Requirement.** None; cleanup.

## 5. Feature-gated product families

These routes are wired and reachable on Cloud when the flag is on. They are
off by default in both profiles (or off on self-hosted), so they are not part
of the 143. They still matter because a debug override or a future default
change can expose a Worker route that is only partially implemented.

| ID | Family | Routes | Current gate | Worker state | Decision |
|---|---|---|---:|---|---|
| S1 | Monitors/alerts | 3 | `features.alerts` (false both) | Routes served, no scheduled evaluation (`alerts.rs`; no Cron caller) | Keep off until a scheduler exists |
| S2 | Reviews | 6 | `features.reviews` plus `_APP_REVIEWS_ENABLED` | Routes served; a review engine landed in the Worker tree during this snapshot, parity unproven | Keep off until engine parity is proven |
| S3 | Videos | 14 | `features.videos` (false both) | Routes served, no transcoder; renditions stay pending | Keep off |
| S4 | Account notifications | 1 | `features.browserAlerts` (false both) | `notifications` routes served (5 call sites) | Can enable later |
| S5 | Organization partners/API keys | 1 | `features.orgApiKeys` (false both) | `tokens` routes served (3 call sites) | Can enable later |

### 5.1 Profile feature matrix

Every flag in `CONSOLE_PROFILES['self-hosted']` is listed here, including the
ones that gate cards or controls rather than whole routes. `Off` means the
self-hosted profile disables it. This is the completeness check for
`console-ui-coverage.md` section 3.2. Flags without a dedicated route family
(`accountMfa`, `accountIdentities`, `accountOAuth`, `accountPasskeys`,
`accountApplications`, `userVerification`, `cookieBanner`, `systemStatus`,
`multiTenancy`, `orgRoles`, `multiRegion`, `edgeNetwork`, `blogDrafts`) are
controls inside a wired screen; their correct gate is the feature check in
that screen, not a new route.

| Flag | Self-hosted | Surfaces it gates | Current gate | Gap |
|---|---|---|---|---|
| `billing` | Off | Account/org billing, `/upgrade`, plan curtains, support | `beforeLoad` on the routes; curtains check `features.billing` | None; `account.payments` double hop is cleanup |
| `usageStats` | On, follows `_APP_USAGE_STATS` | Usage charts, overview chart | Runtime capability check | Unsourced metrics return empty series; data gap, not a gate |
| `activity` | Off | Project/user/team activity | Route `beforeLoad`; helper lacks feature check | Tighten `canAccessProjectActivity` |
| `init` | Off | `/init`, init promo banner | `isInitSurfaceEnabled()`; banner uses `getEnvProfileFeatures` | Profile resolver parity (6.1) |
| `marketing` | Off | 42 marketing routes | Server middleware plus `beforeLoad` | None |
| `partnersDocs` | Off | `/docs/partners` | `shouldBlockPartnersDocs()` | None |
| `multiTenancy` | Off | Org switcher, create-org, transfer entry | Feature checks in header/overview/command center | None |
| `orgRoles` | Off | 39 route loaders; `FULL_ACCESS` | `whenOrgRoles` returns full access | None by design |
| `systemStatus` | Off | Header status link | Feature check | None |
| `accountMfa`, `accountIdentities`, `accountOAuth`, `accountPasskeys`, `accountApplications` | Off | Account security cards, sign-in OAuth, passkeys, applications | Feature checks in account views and auth forms | None; no standalone route |
| `compliance` | Off | Org compliance settings | `beforeLoad` | None |
| `orgApiKeys` | Off | Org partners/API keys | `beforeLoad` plus RBAC | None; see S5 |
| `agent` | Off | Agent org/project, MCP callbacks | Feature only in places | C2, C17 |
| `notifications`, `browserAlerts` | Off | Account notifications, build alerts | Feature check | None; see S4 |
| `databaseBackups` | Off | Backup tabs/modals | Feature check; backups route guarded | C8 replication only |
| `databasePitrRestore` | Off | PITR restore controls | Feature check | None |
| `databaseSpecifications` | Off | Specification tab and compute card | Loader check | C8 replication only |
| `nativeDbsMongo` | Off | Mongo database surface | `isCloudProfile() && features.nativeDbsMongo` | None; zero-route surface, no Worker Mongo service |
| `videos` | Off | 14 video routes | `beforeLoad` | None; see S3 |
| `reviews` | Off | 6 review routes | `beforeLoad` plus `_APP_REVIEWS_ENABLED` | None; see S2 |
| `alerts` | Off | 3 monitor routes | `beforeLoad` | None; see S1 |
| `analytics` | Off | 5 analytics routes | `beforeLoad` | None; see C7 |
| `projectEnvironments` | Off | Environment create route and project list filters | List filters use the flag; route does not | C18 |
| `affiliates` | Off | Account affiliates, `/i/$linkId` | Account route guarded; short link not | C20 |
| `multiRegion` | Off | Region picker/labels | Feature check | None; Cloud regions |
| `edgeNetwork` | Off | Domain CNAME target | Feature check | None; Cloud edge |
| `userVerification`, `cookieBanner` | Off | Post-signup verification, consent banner | Feature checks | None |
| `blogDrafts` | Off | Draft blog content | Feature check | None |
| `appwritePush` | On | Push provider wizard and QoS | Feature check | None |

Note on `usageStats`: self-hosted keeps it on by default and follows
`_APP_USAGE_STATS` at runtime (`lib/console-profiles.ts`,
`resolveBackendUsageStatsAvailability`). Usage routes are served by
`usage.rs`, but metrics without a local source return an empty series. That is
a data-completeness issue, not a Cloud-only gate; see
`console-api-coverage.md` "Remaining behavioural gaps".

### L1. Local SSR/content handlers (50 sources)

**Routes.** 30 `_api/**` handlers (ask/A2A, OG images, generator cover/diagram,
blog/changelog RSS, changelog JSON, sitemap/news, schemamap, debug IP, hello,
references API, Bird and Resend proxies, OpenAPI JSON) and 20 content/export
handlers (`.md` exports, `llms.txt`, `robots.txt`, `sitemap.xml`, CLI install
scripts, icon sprite).

**Current behavior on self-hosted.** Served by the Console server, not the
Worker. `selfHostedRoutesMiddleware` only redirects **document** requests
(`isPreLaunchDocumentRequest`); fetch/XHR calls to `_api/**` can still execute
if the route is invoked directly. The Bird and Resend proxy handlers talk to
third-party services with deployment secrets. That is unnecessary attack
surface for a self-hosted console.

**Correct gate.** Build-time exclusion is better than a runtime gate: do not
ship marketing/docs/generator/Bird/Resend handlers in the self-hosted image.
If they must stay for the Cloud build, require an authenticated console
session and a Cloud profile for the third-party proxies. The content exports
and CLI installers are harmless but unused on self-hosted.

**Worker capability.** N/A. These are Console server handlers with no Worker
contract.

**Requirement.** None; build exclusion.

## 6. Self-hosted boundary mechanics

### 6.1 Profile resolution

Two different functions decide the profile:

- `getProfileFromEnv()` (used by `getActiveProfileId` and
  `getProfileFeaturesForCookieHeader`) reads `VITE_CONSOLE_PROFILE`; when unset
  it infers from the endpoint (`detectProfileFromEndpoint`).
- `getEnvProfileId()` (used by `getEnvProfileFeatures`, the self-hosted route
  middleware and prerender) defaults to `cloud` when the env var is unset and
  never infers from the endpoint.

`docker-compose.yml` sets `VITE_CONSOLE_PROFILE=self-hosted` for the
self-hosted image, so the supported deployment is consistent. A custom
deployment that omits the variable gets inconsistent layers:
`selfHostedRoutesMiddleware` (`src/server/middleware/self-hosted-routes.ts`)
sees `cloud` and lets a non-console path through, while
`marketingDisabledMiddleware` and the route guards use endpoint detection and
see `self-hosted`. The result is redirect timing that depends on which layer
runs, plus wrong init-promo/SSR decisions. It is not a full Cloud console
render, because the route guards themselves use `getProfileFromEnv`.

**Correct behavior.** One resolver for server and client. If the env var is
unset and the endpoint is not `cloud.appwrite.io`, treat it as self-hosted on
both passes, or fail fast with a startup warning. Do not let the middleware
default diverge from the route-guard inference.

### 6.2 Route allowlist

`isSelfHostedAllowedPath` allows `/`, console auth paths, console areas
(`projects`, `organizations`, `account`, `blocks`, `impersonate`, `init`,
`generator`, `assistant`, `agent`, `upgrade`, `transfer`), `/debug/*`, `/reset`
and `/player/*`. It is consumed twice:

- `selfHostedRoutesMiddleware` (`src/server/middleware/self-hosted-routes.ts`)
  runs before a document request renders and returns a 302 to `/sign-in`.
- `SelfHostedRouteRedirect` (`components/global/auth/SelfHostedRouteRedirect.tsx`)
  is the post-hydration fallback for a debug profile override.

The middleware is the effective gate for a normal self-hosted page load. The
component is not: it runs in a `useEffect`, after a route loader can already
have fired. Neither distinguishes `/agent`, `/upgrade` or `/init` from
`/projects`; those rely on their own gates. Keep the allowlist for legacy
paths, and fix the family gates instead of growing the list.

### 6.3 Marketing and docs

`marketingDisabledMiddleware`
(`src/server/middleware/marketing-disabled.ts`) rejects marketing and docs
document requests before render, and `redirectIfMarketingDisabled` in the
`_marketing` and `docs` `beforeLoad` is defense in depth. The middleware and
the route guard both use the endpoint-aware resolver, so they agree on a
self-hosted endpoint. `MARKETING_DISABLED_BOOT_SCRIPT` covers a debug override
stored in localStorage before hydration. This is the model the other families
should follow: a server-side gate plus a hydration override, not a component
check.

### 6.4 Worker console redirects

`crates/fullboard/worker/src/console/redirects.rs` redirects `/`, `/mfa`,
`/auth`, `/login`, `/register`, `/recover`, `/invite`, `/auth/*` and
`/register/*` to `_APP_CONSOLE_URL`. It does not host the Console and cannot
serve any of the Cloud-only screens. The self-hosted Console is a separate Bun
process (see `docs/deployment.md` runtime gap F20). Any plan that assumes the
Worker can render a fallback page is wrong; the Worker can only redirect or
return the API 404.

### 6.5 API 404 boundary

Unknown `/v1/*` paths return:

```json
{
  "message": "Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.",
  "code": 404,
  "type": "general_route_not_found"
}
```

This is the correct backstop for all 20 Cloud-only families. It is not a
substitute for a guard: the Console should not send the request in the first
place, because a thrown loader error replaces the intended redirect with an
error screen.

### 6.6 Doc deltas at this HEAD

Four rows in `console-ui-coverage.md` are stale or incomplete and should be
corrected the next time that document is refreshed. This file does not edit it.

| Audit claim | Current HEAD | Evidence |
|---|---|---|
| `/projects/$projectId/stores` has no cloud gate | Guarded | `apps/console/src/routes/_public/projects.$projectId.stores.tsx` has `beforeLoad` + `isCloudProfile()` + redirect |
| `/domains/continue` has no cloud gate | Guarded | `apps/console/src/routes/domains.continue.tsx` has `beforeLoad` + `isCloudProfile()` + redirect to `/account` |
| Backups/PITR/specs are feature and profile gated | Partially true | `settings.replication.tsx` has no guard; the backup routes and specification route are guarded |
| Dedicated DBs are correctly gated by `isCloudProfile()` | Render-gated only | Layouts return early and render `DatabaseTypeUnavailable`; child loaders still run |

## 7. Top 20 user-visible flows

### 7.1 Guard now (items 1-20)

The top 20 are all guard-now items: each is reachable or partially reachable on
a self-hosted deployment at this HEAD and either sends a Cloud API request,
renders a Cloud-only screen, or leaves the deployment. The implement-later
backlog in 7.2 is deliberately outside this count.

| # | Flow | Files to change | Why it is wrong today | Fix |
|---:|---|---|---|---|
| 1 | MySQL deep link calls the Cloud managed-DB API | `routes/_public/projects.$projectId.databases.mysql.$databaseId.tsx`; `components/pages/projects/$projectId/databases/mysql/mysql-tab-route-loader.ts`; child routes `*.index.tsx`, `*.sql.tsx`, `*.connections.tsx`, `*.monitor.tsx`, `*.roles.tsx`, `*.settings.*.tsx`, `*.tables.*.tsx` | Layout returns early; child loaders fire `mysqlDatabaseQueryOptions` and 404 | Throw `redirect` to `/projects/$projectId/databases` in the layout `beforeLoad`; add `enabled: isCloudProfile()` to the query options |
| 2 | PostgreSQL deep link calls the Cloud managed-DB API | `routes/_public/projects.$projectId.databases.postgres.$databaseId.tsx`; `components/pages/projects/$projectId/databases/postgres/postgres-tab-route-loader.ts`; the equivalent child routes | Same as row 1 | Same as row 1 |
| 3 | "Unavailable" screen is a dead end and can be replaced by an error | `components/pages/projects/$projectId/databases/_components/DatabaseTypeUnavailable.tsx`; `components/pages/projects/$projectId/databases/mysql/MysqlShell.tsx`; `components/pages/projects/$projectId/databases/postgres/PostgresShell.tsx`; `routes/_public/projects.$projectId.databases.$dbKind.$databaseId.tsx`; `lib/databases/dedicated-engine.ts`; `lib/database-routes.ts` | It renders only when the parent component reaches the branch; a thrown child loader wins; copy does not say Cloud-only; the product layout also uses it for DocumentsDB/VectorsDB after running queries | Redirect before render in both layouts; if the screen remains for Cloud plan states, say "Available on Appwrite Cloud" and keep the back link |
| 4 | Project environment creation submits to a missing API | `routes/_public/projects.$projectId.environments.create.tsx`; `components/pages/projects/$projectId/environments/create/CreateEnvironmentWizardView.tsx`; `lib/react-query/hooks/project-environments.ts`; `lib/appwrite/project-environments.ts` | No guard; `POST /v1/project/environments` 404s | `beforeLoad`: `isCloudProfile() && features.projectEnvironments`, else redirect to project overview |
| 5 | OAuth2 consent page loads on self-hosted | `routes/_auth/oauth2.consent.tsx`; `lib/oauth2/cimd.ts`; `components/global/auth/OAuth2ConsentCard.tsx` | No guard; calls `sdk.forConsole.oauth2.*` | `beforeLoad`: `if (!isCloudProfile()) throw notFound()` |
| 6 | OAuth2 device page loads on self-hosted | `routes/_auth/oauth2.device.tsx`; `components/global/auth/OAuth2DeviceCodeInput.tsx` | No guard; calls `sdk.forConsole.oauth2.createGrant` | Same as row 5 |
| 7 | Agent organization tree is reachable with a debug flag | `routes/_public/organizations.$orgId.agent.tsx`; `components/pages/agent/Layout.tsx`; `lib/console-access-checks.ts` (`canShowAgentMcpConnectCta`) | Gate checks `features.agent` only; debug override bypasses it | `beforeLoad`: `isCloudProfile() && features.agent`; add profile check to the access helper |
| 8 | Project agents is reachable with debug + RBAC | `routes/_public/projects.$projectId.agents.tsx`; `lib/console-rbac-loader.ts` (`canAccessProjectAgentConnect`); `lib/debug-overrides.ts` | Gate checks debug + RBAC only; self-hosted RBAC is `FULL_ACCESS` | Add `isCloudProfile()` before the debug check; move to `beforeLoad` |
| 9 | Agent MCP callbacks resolve on self-hosted | `routes/_auth/agent.mcp.callback.tsx`; `routes/_auth/assistant.mcp.callback.tsx`; `lib/assistant/mcp-oauth.ts` | No guard; Cloud-only callback surface | `beforeLoad`: `if (!isCloudProfile()) throw notFound()` |
| 10 | Affiliate short link leaves the deployment | `routes/i.$linkId.tsx`; `lib/affiliates/invite-url.ts` | Server 302 to the Cloud affiliate API with no profile check | Check `isCloudProfile()` in both the server handler and `beforeLoad`; return 404 or `/sign-up` |
| 11 | Marketplace share hop prefetches a Cloud app | `routes/_public/marketplace.$appId.tsx`; `lib/react-query/hooks/apps.ts` (`organizationAppQueryOptions`) | `beforeLoad` prefetches the app before any profile check; query is enabled by `appId` only | Make `isCloudProfile()` the first statement; skip the prefetch and redirect to the organization |
| 12 | Database replication tab calls the Cloud dedicated-DB API | `routes/_public/projects.$projectId.databases.$dbKind.$databaseId.settings.replication.tsx`; `routes/_public/projects.$projectId.databases.mysql.$databaseId.settings.replication.tsx`; `routes/_public/projects.$projectId.databases.postgres.$databaseId.settings.replication.tsx`; `lib/databases/database-compute.ts` | No guard; `dedicatedDatabaseByIdQueryOptions` runs before `canConfigureDedicatedReplication` | `beforeLoad`: `isCloudProfile() && features.databaseSpecifications`, else redirect to settings |
| 13 | Dedicated database types appear as "coming soon" on self-hosted | `components/pages/projects/$projectId/databases/create/CreateDatabaseWizardView.tsx`; `lib/databases/dedicated-engine.ts`; `lib/database-routes.ts` | `resolveDedicatedType` marks Postgres, MySQL, DocumentsDB and VectorsDB `comingSoon: true` when `!isCloudProfile()`, implying they will ship on self-hosted | Hide the Cloud-only type cards on self-hosted, or label them "Available on Appwrite Cloud" with no disabled create path |
| 14 | Self-hosted profile resolvers disagree on first paint | `lib/console-profiles.ts` (`getEnvProfileId`, `getProfileFromEnv`, `detectProfileFromEndpoint`); `src/server/middleware/self-hosted-routes.ts`; `src/server/middleware/marketing-disabled.ts`; `lib/init/org-promo-banner.ts` | `selfHostedRoutesMiddleware` defaults to `cloud` when `VITE_CONSOLE_PROFILE` is unset; marketing middleware and route guards infer from the endpoint | Use one resolver in both middlewares and the guards; warn or fail fast when the profile is ambiguous |

Remaining guard-now items (15-20) of the top 20:

| # | Flow | Files | Fix |
|---:|---|---|---|
| 15 | Debug preview routes are public production screens | `routes/_public/debug.*.tsx` (19 files); `lib/self-hosted-route-access.ts` | Dev/preview flag, off by default; remove `/debug` from the allowlist unless enabled |
| 16 | Internal previews and scaffold ship in production | `routes/_public/blocks.tsx`; `routes/_public/cache.tsx`; `routes/_public/comps.tsx`; `routes/_protected/example-protected-route.tsx`; `lib/marketing/marketing-route-shell.ts` | Remove or gate behind the same preview flag |
| 17 | Advisor placeholder is addressable | `routes/_public/projects.$projectId.advisor.tsx`; `components/global/layout/Sidebar.tsx` | `notFound()` or remove the route and the disabled item |
| 18 | Imagine is an orphaned mock screen | `routes/_public/projects.$projectId.imagine.tsx`; `components/pages/projects/$projectId/imagine/View.tsx` | Remove, or gate behind a preview flag and add a real API |
| 19 | Sales wizard is reachable without billing | `routes/_public/sales.tsx`; `lib/sales/contact-sales.ts` | Add `features.billing`; if self-hosted needs a contact path, use a plain link |
| 20 | Project custom domains calls the Cloud organization-domain API | `components/pages/projects/$projectId/settings/Domains.tsx`; `lib/react-query/hooks/domains.ts` (`organizationDomainsQueryOptions`, `useOrganizationDomains`) | Enable the org-domain query only when `isCloudProfile()`; hide the apex/org-domain linkage on self-hosted |

Two lower-impact cleanups are outside the top 20 but belong in the same guard
pass: delete the disabled `logs`/`errors` sidebar items that have no route
(`components/global/layout/Sidebar.tsx`), and make `account.payments.tsx` check
`features.billing` before its redirect instead of hopping through
`/account/payment-methods`.

### 7.2 Implement later (outside the top 20)

These are absent by design. The guard keeps them out today; implementing them
would be a product decision, not a Console fix. They are listed separately so
the top-20 guard work is not diluted by multi-quarter product bets.

| # | Capability | Current self-hosted behavior | What shipping it requires | Order |
|---:|---|---|---|---|
| L1 | Organization domains purchase/transfer/DNS | Redirected to the organization overview | Registrar + DNS API, checkout, billing, renewal; Worker proxy extension for org domains | Last |
| L2 | Billing, invoices, credits, add-ons | Redirected or hidden | Stripe/billing ledger, tax, plans, metering, invoice PDFs | Last |
| L3 | AI agent + automations + MCP | Hidden by feature; debug leak fixed above | Agent runtime, model gateway, conversation/memory store, MCP registry, approvals | Later |
| L4 | App distribution/marketplace | Hidden by `isCloudProfile()` | Build/sign/publish pipeline, catalog, review, installation model | Last |
| L5 | Dedicated PostgreSQL/MySQL provisioning | Redirected after the guard fix | Managed DB control plane, regions, compute tiers, pooling, backups, PITR | Last |
| L6 | Product analytics | Hidden by `features.analytics` | Event ingestion, property model, query API, retention | Later |
| L7 | WAF | Hidden by `isCloudProfile()` | Rule engine, edge enforcement, attack analytics, bypass | Later |
| L8 | Per-database backups/PITR | Hidden by features | Backup service, archive storage, retention, restore orchestration | Later |
| L9 | OAuth2 provider server | Hidden by `canShowProjectOAuth2Server` | Client apps, secrets, grants, PAR, device flow, introspection, consent | Later |
| L10 | Activity feed | Hidden by `features.activity` | Append-only audit store and query API | Later |
| L11 | Project environments | Guarded above; currently broken if reached | Project hierarchy API, resource copy, environment-scoped routing | Later |
| L12 | Education/affiliates/upgrade | Hidden or redirected | Program/business services | Last |

## 8. Test plan: static route guard tests, no Bun build

The plan is deliberately static. It reads source text and the family manifest,
does not import route modules, does not start Vite, and does not run
`bun run build`. Two implementations share one manifest:

- **Primary (CI):** `apps/console/tests/unit/cloud-route-guards.test.ts`,
  using `bun:test`, `node:fs` and `node:path`. It runs with
  `bun test tests/unit/cloud-route-guards.test.ts`, no bundler.
- **No-Bun fallback:** `apps/console/scripts/check-cloud-route-guards.mjs`,
  Node 22+, built-ins only. This is the check that can run in this snapshot,
  where Bun is absent.

Both read `apps/console/tests/fixtures/cloud-route-families.json`:
`{ id, class, requiresProfile, requiresFeature, routes: [...], guardFile,
workerStatus }` for the 30 UI families. The fixture is generated once from the
inventory in this document and reviewed like code; it is not generated at
build time.

### 8.1 Checker algorithm

1. **Manifest completeness.** Every route in the fixture exists; no route file
   under `src/routes` that matches a family glob is missing from the fixture.
   Counts must be 143 cloud-only, 77 frontend-only and 25 feature-gated.
2. **Ancestor resolution.** For a route file `a.b.c.tsx`, check the file, then
   `a.b.tsx`, then `a.tsx`. A route passes if the file or an ancestor has a
   `beforeLoad` that can throw, or a `loader` whose first guard statement can
   throw before any query.
3. **Blocking, not rendering.** For every family with
   `requiresProfile: true`, the guard text must contain `isCloudProfile()` or
   a helper listed in `PROFILE_HELPERS` (verified separately to call it), and
   the branch must contain `throw redirect` or `throw notFound`. A bare
   `return` or a component branch is a violation. This is the check that
   catches C1.
4. **Feature and profile.** For families with `requiresFeature`, the guard
   must contain both the profile and the feature, unless the family record
   explicitly says feature-only (C16, C19) or profile-only (C4, C12, C15).
5. **No prefetch before the guard.** For each loader, find the first
   `ensureQueryData`, `fetchQuery`, `prefetchQuery`, `sdk.` or `client.call`
   and the first guard. Flag when the query comes first. Exempt files with a
   recorded `guardFile` that is a parent route.
6. **Deny path.** Assert `isSelfHostedAllowedPath` does not allow `/i/`,
   `/marketplace/`, `/oauth2/` or `/docs/`; assert `/debug/` is allowed only
   when the preview flag is on.
7. **Preview quarantine.** Every `routes/_public/debug.*.tsx` and the three
   internal previews must reference the preview flag or be absent from the
   manifest.
8. **Worker boundary (optional, separate check).** Read
   `crates/fullboard/worker/src/lib.rs` and assert no dispatch arm exists for
   `/v1/agent`, `/v1/domains`, `/v1/analytics`, `/v1/waf`, `/v1/backups`,
   `/v1/apps`, `/v1/postgresql` or `/v1/mysql`. This is a static string check,
   not a Rust test; the runtime check below is stronger.

### 8.2 Test cases (Bun wrapper)

| Test | Assertion |
|---|---|
| `manifest covers the audits` | Counts 143 / 77 / 25 / 50; every route file exists |
| `no unguarded cloud family` | `unguarded=0`; every C-family route resolves to a blocking guard |
| `dedicated SQL redirects at the layout` | `mysql.$databaseId.tsx` and `postgres.$databaseId.tsx` contain `throw redirect` inside the `!isCloudProfile()` branch, and no `return` instead |
| `agent gates include profile` | `organizations.$orgId.agent.tsx`, `projects.$projectId.agents.tsx`, both MCP callbacks contain `isCloudProfile()` |
| `environments is guarded` | `environments.create.tsx` contains `beforeLoad`, `projectEnvironments`, `isCloudProfile()` |
| `oauth2 pages 404` | `oauth2.consent.tsx` and `oauth2.device.tsx` contain `notFound()` behind `!isCloudProfile()` |
| `affiliate server handler is guarded` | `i.$linkId.tsx` contains `isCloudProfile()` in the server handler and `beforeLoad` |
| `preview routes are dev-gated` | Each `debug.*` and internal preview references the preview flag or is removed |
| `self-hosted allowlist` | `/i/`, `/marketplace/`, `/oauth2/`, `/docs/` are denied; `/debug/` requires the flag |
| `profile resolver parity` | `getEnvProfileId` and `getProfileFromEnv` call the same resolver; endpoint fixtures produce the same id |
| `no Cloud call before guard` | The checker's line-order rule reports zero violations |

### 8.3 Commands

```sh
# No Bun, no build: the primary check in this snapshot.
node apps/console/scripts/check-cloud-route-guards.mjs

# Optional JSON output for CI annotations.
node apps/console/scripts/check-cloud-route-guards.mjs --json

# When Bun is available, the same manifest under the unit runner.
cd apps/console && bun test tests/unit/cloud-route-guards.test.ts

# Do not run for this check:
#   bun run build
#   bun run generate:routes
#   vite build
```

Expected summary line:

```text
families=30 cloud=143 frontend=77 feature=25 local=50 unguarded=0 violations=0
```

`families` counts the 30 UI families (20 C + 5 F + 5 S). `local=50` covers L1,
which is checked by the build-exclusion rule rather than a route guard. The
document as a whole therefore has 31 families, 30 of them UI.

### 8.4 Worker boundary checks

Run against a self-hosted Worker, not a build:

```sh
API=https://<self-hosted-api>
for path in \
  /v1/agent/conversations \
  /v1/domains \
  /v1/apps \
  /v1/analytics/properties \
  /v1/waf/rules \
  /v1/backups \
  /v1/postgresql \
  /v1/mysql \
  /v1/oauth2/authorize
do
  code=$(curl -s -o /tmp/opencode/body.json -w '%{http_code}' "$API$path")
  type=$(jq -r .type /tmp/opencode/body.json)
  printf '%s %s %s\n' "$code" "$type" "$path"
done
```

Every line must be `404 general_route_not_found`. This proves the API boundary
while the UI guard is being fixed.

### 8.5 CI wiring

- Add the Node checker as a required job on every Console change. It needs no
  install, no Bun and no network; runtime target is under 5 seconds.
- Keep the Bun wrapper as an optional lane for developers who have Bun.
- Add the Worker boundary check to the self-hosted smoke job, not the unit
  lane.
- The checker failure must name the family id, the route file and the missing
  guard, for example:
  `C1 unguarded: routes/_public/projects.$projectId.databases.mysql.$databaseId.sql.tsx (no blocking guard in self or ancestors)`.

## 9. Acceptance criteria

A change set is accepted when all of the following are true. These are written
as gates, not aspirations.

1. **Inventory:** the checker reports
   `families=30 cloud=143 frontend=77 feature=25 local=50 unguarded=0 violations=0`
   and exits 0.
2. **Cloud family guards:** every C1-C20 route resolves to a guard that throws
   `redirect` or `notFound` in its own file or an ancestor, before any loader
   query. No family relies on a component branch or a `useEffect`.
3. **Dedicated SQL:** on a self-hosted profile, every deep link under
   `databases/{postgres,mysql}/:databaseId/...` lands on
   `/projects/$projectId/databases` and makes zero requests to the dedicated
   database API. The unavailable screen is not used as the self-hosted answer.
4. **Unguarded routes:** project environments, OAuth2 consent, OAuth2 device,
   affiliate short links, marketplace share hops, agent organization/project
   routes and both MCP callbacks are unreachable on self-hosted (redirect or
   404, per the family record).
5. **No early Cloud calls:** for every loader in a Cloud-only family, the first
   profile/feature guard precedes the first `ensureQueryData`, `fetchQuery`,
   `prefetchQuery`, `sdk.` or `client.call`.
6. **Worker boundary:** the nine representative Cloud-only API paths in
   section 8.4 return `404 general_route_not_found` with a JSON body.
7. **Profile parity:** server-rendered HTML and the hydrated client agree on
   the profile for a self-hosted endpoint even when
   `VITE_CONSOLE_PROFILE` is unset, or the deployment fails fast with a clear
   startup error. There is no flash of marketing or Cloud-only chrome.
8. **Preview hygiene:** debug and internal preview routes are absent from a
   production self-hosted build, or require an explicit preview flag that
   defaults off. The scaffold route is removed.
9. **Marketing/docs:** a self-hosted request to `/home`, `/pricing`, `/blog/*`
   or `/docs/*` redirects before rendering marketing HTML; `/` still routes
   guests to sign-in and signed-in users into the Console.
10. **No build dependency:** the required checker runs with Node built-ins,
    no `node_modules` install, no Bun, no Vite and no network; runtime is under
    5 seconds. The Bun wrapper is optional and uses the same fixture.
11. **Documentation:** the family manifest in this file matches the checker
    fixture. If a family is added or removed, both change in the same PR. The
    stale rows called out in section 6.6 are corrected in the next
    `console-ui-coverage.md` refresh, not silently ignored.
12. **No regressions:** on a Cloud profile, the same manifest reports zero
    violations, and none of the new guards redirects a route that is wired on
    Cloud. This is a static check of guard conditions, not a runtime pass of
    all 241 loaders.

## 10. Re-check

```sh
# Snapshot
git rev-parse HEAD
find crates/fullboard/worker/src -name '*.rs' -print0 | sort -z | xargs -0 cat | sha256sum

# Family counts from the published inventory
awk -F'|' '/\| C \||\| C† \|/ {gsub(/^ +| +$/,"",$2); print $2}' docs/console-ui-coverage.md | sed 's/`//g' > /tmp/opencode/cloud_routes.txt
wc -l < /tmp/opencode/cloud_routes.txt
# expected 143

# Routes with no own guard (ancestors may still guard)
(
  cd apps/console/src/routes
  while read -r f; do
    [ -f "$f" ] || { echo "MISSING $f"; continue; }
    grep -qE 'beforeLoad|isCloudProfile|getActiveProfileFeatures|canAccess|canShow|redirect\(' "$f" || echo "NO-GUARD $f"
  done < /tmp/opencode/cloud_routes.txt
)

# Dedicated DB layout behavior
rg -n 'isCloudProfile|DatabaseTypeUnavailable|throw redirect' \
  apps/console/src/routes/_public/projects.\$projectId.databases.mysql.\$databaseId.tsx \
  apps/console/src/routes/_public/projects.\$projectId.databases.postgres.\$databaseId.tsx

# Unguarded routes named in section 7
rg -n 'beforeLoad|isCloudProfile|notFound' \
  apps/console/src/routes/_public/projects.\$projectId.environments.create.tsx \
  apps/console/src/routes/_auth/oauth2.consent.tsx \
  apps/console/src/routes/_auth/oauth2.device.tsx \
  apps/console/src/routes/i.\$linkId.tsx

# Worker boundary
rg -n '"/v1/agent|"/v1/domains|"/v1/analytics|"/v1/waf|"/v1/backups|"/v1/apps|"/v1/postgresql|"/v1/mysql' \
  crates/fullboard/worker/src/lib.rs

# Profile resolver
rg -n 'getEnvProfileId|getProfileFromEnv|detectProfileFromEndpoint' \
  apps/console/src/lib/console-profiles.ts
```

## 11. Top 10 priorities

1. **Stop the Cloud database leak (C1, C1b).** Throw a redirect in both
   dedicated `$databaseId.tsx` layouts and in the product
   `databases.$dbKind.$databaseId.tsx` layout for DocumentsDB/VectorsDB, and
   make the dedicated/product query options `enabled: isCloudProfile()`. This
   closes the 49-route dedicated family and the Cloud-only product kinds to
   self-hosted deep links, and removes the largest source of Cloud API noise.
2. **Guard project environments (C18).** One `beforeLoad` closes a route that
   currently submits to a missing API and creates invisible records.
3. **404 the OAuth2 protocol pages (C13).** Consent and device are not
   navigable screens; they must not render on a deployment without an OAuth2
   provider server.
4. **Complete the agent profile gate (C2, C17).** Add `isCloudProfile()` to
   the organization layout, the project route, the access helper and both MCP
   callbacks. Keep the feature check as the second condition.
5. **Fix the database Cloud tabs (C8).** Guard replication before its first
   query. The backup and specification routes are already guarded, and the
   table/collection backup redirects converge on the guarded database-level
   route.
6. **Close the outbound leaks (C20, C9).** The affiliate short link and the
   marketplace share hop must check the profile before they redirect or
   prefetch.
7. **Unify profile resolution (section 6.1).** One resolver in the route
   guards and both middlewares, plus a startup warning when the profile is
   ambiguous. This prevents redirect timing from depending on which layer runs.
8. **Quarantine preview and non-product surfaces (F3, F4, F5, L1).** Put
   debug and internal previews behind a flag that defaults off, remove the
   scaffold, take `/debug` out of the self-hosted allowlist unless the flag is
   on, and exclude the Bird/Resend proxy handlers from the self-hosted build.
9. **Remove or gate the placeholders (7.1 rows 17-20 and the two cleanups
   below that table).** Advisor, Imagine, sales, the logs/errors "soon" items
   and the organization-domain lookup on the project domains page are small
   changes that remove misleading screens.
10. **Make the static checker a gate.** Add the Node checker and its fixture to
    CI, keep the Bun wrapper optional, and use the same manifest for the next
    `console-ui-coverage.md` refresh so the family counts cannot drift again.