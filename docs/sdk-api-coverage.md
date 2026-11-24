# SDK → Rust Worker API coverage

Read-only audit of the **published SDK surface** against the routes served by
`crates/fullboard/worker`. The Console-only audit in
[`console-api-coverage.md`](console-api-coverage.md) is a separate view: it
counts `apps/console` call sites and deliberately ignores SDK methods the
Console never calls. This report covers every method the SDK specs publish.

- **Snapshot:** 2026-11-24T21:44Z, `HEAD 41d269679425`, worker `src/`
  SHA-256 `ab2bb2098196dcbefc20db656ac9bffa499b6dd02306e360a1e642ddad856765`.
  The worker working tree was being modified by another process during the
  audit (147 modified/untracked paths at the start, 78 under
  `crates/fullboard/worker/src`). Counts describe that snapshot only.
- **Not run:** the Worker was not built or deployed; no request was sent to a
  running instance. This is static source analysis. PHP is not installed, so
  the OpenAPI/SDK generator was not executed either.
- **No secrets:** no token, key, cookie, or environment value is reproduced.

## Method

1. Inventory the SDK method universe from
   [`app/config/sdks/parameters.lock.json`](../app/config/sdks/parameters.lock.json),
   the per-platform parameter lock used by
   [`tests/unit/SDK/ParametersTest.php`](../tests/unit/SDK/ParametersTest.php).
   It records every published method for `client`, `server`, and `console`
   (789 distinct `service.method` names).
2. Cross-check the lock against the `label('sdk', new Method(...))` metadata in
   [`src/Appwrite/Platform/Modules`](../src/Appwrite/Platform/Modules) and the
   HTTP route each action declares with `setHttpMethod()` / `setHttpPath()`.
3. Resolve the 12 `Method` blocks whose namespace/name/path use a runtime
   expression: the 65 OAuth2 provider updates in
   [`Project/Http/Project/OAuth2/Base.php`](../src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2/Base.php),
   the six VCS authorize actions under
   [`VCS/Http`](../src/Appwrite/Platform/Modules/VCS/Http), and the two bulk
   create methods in the Databases module.
4. Check each route against `dispatch_rest` in
   [`crates/fullboard/worker/src/lib.rs`](../crates/fullboard/worker/src/lib.rs)
   and each module's `matches` / `Route::lookup` / `match` table.
5. Classify at **route level**: a method is `served` when its HTTP method and
   path are dispatched, `partial` when the route exists but a documented
   feature is missing or rejected, and `missing` when no route exists.

Status values:

- **Served** — dispatched and handled.
- **Partial** — dispatched, but a documented input/output path is degraded
  (501, empty result, or a narrower contract).
- **Missing** — no HTTP route in this snapshot.
- **Preview-only** — hidden from normal SDK builds by
  `_APP_SDK_PREVIEW !== 'enabled'`. These are counted separately and are not
  part of the normal missing total. They can still be missing in the Worker.

## What could and could not be parsed

- `public/sdk/**` **does not exist**. Generated SDK sources are not checked in.
  The repository contains three partial SDK snapshots:
  [`public/sdk-console`](../public/sdk-console),
  [`public/sdk-project`](../public/sdk-project), and
  [`public/sdk-web`](../public/sdk-web). Each exposes only seven services
  (`account`, `avatars`, `databases`, `functions`, `locale`, `storage`,
  `teams`) and is not the published surface.
- `app/config/specs/**` **does not exist**. `app/config/specifications.php` is
  a compute-plan catalog, not the API spec. The OpenAPI document is generated
  on demand by
  [`src/Appwrite/Platform/Tasks/Specs.php`](../src/Appwrite/Platform/Tasks/Specs.php)
  and is not committed.
- [`app/config/sdks.php`](../app/config/sdks.php) contains the platform/SDK
  matrix (4 platform groups, 26 SDK keys including `rest` and `graphql`), not
  the method list.
- The method lock is the authoritative published-method inventory. The PHP
  actions are the authoritative route inventory. Twelve `Method` blocks need
  runtime interpretation; all were resolved from their declaring subclass or
  base class.
- `notifications.getLogo` is declared as a `MethodType::LOCATION` action and is
  absent from every SDK platform lock. It is reported here but **not counted**
  in the published totals.
- GraphQL metadata was read from
  `target/debug/build/fullboard-worker-*/out/graphql-metadata.json`, generated
  by [`crates/fullboard/worker/build/graphql.rs`](../crates/fullboard/worker/build/graphql.rs).
  It lists 723 routes and 6 unresolved blocks.
- **Cloud-only services** in the Console audit (`domains`, `organizations`
  billing, `agent`, `apps`, `postgresql`, `mysql`, `analytics`, `oauth2`,
  `waf`, `backups`, `affiliates`, `manager`, `zero`) have no PHP route in this
  repository and no entry in the SDK method lock. They are not counted in any
  table below; implementing them from this reference is not possible.

## Totals

| Metric | Count |
|---|---:|
| Distinct SDK methods in the lock (client ∪ server ∪ console) | 789 |
| Normal-build published methods (lock minus 44 preview-only) | 745 |
| Served (normal) | 703 |
| Partial (normal) | 16 |
| Missing (normal) | 26 |
| Preview-only methods (separate surface) | 44 |
| Preview-only with a Worker route | 39 |
| Preview-only without a Worker route | 5 |
| Normal methods with full route handling (served + partial) | 719 / 745 (96.5%) |
| Normal methods fully served | 703 / 745 (94.4%) |
| All locked methods with a Worker route (incl. preview) | 758 / 789 (96.1%) |

The normal missing total is **26 methods across 21 routes**: 4 project
SMTP/LDAP, 8 Functions/Sites template and VCS deployments, and 14 Users
MFA/passkey methods. The preview-only missing total is **5 methods**, all
project video-profile settings.

## Summary by service

`Methods` is the full lock count. `Served`, `Partial`, and `Missing` count the
normal-build surface only; `Preview` is the number hidden in normal builds.
`Methods = Served + Partial + Missing + Preview`.

| Service | Methods | Served | Partial | Missing | Preview | Status |
|---|---:|---:|---:|---:|---:|---|
| account | 77 | 77 | 0 | 0 | 0 | Complete |
| advisor | 5 | 5 | 0 | 0 | 0 | Complete |
| alerts | 3 | 3 | 0 | 0 | 0 | Complete |
| avatars | 14 | 8 | 6 | 0 | 0 | **Partial** — project-scoped photo auth |
| console | 6 | 6 | 0 | 0 | 0 | Complete |
| databases | 72 | 70 | 2 | 0 | 0 | **Partial** — query compiler |
| documentsDB | 33 | 31 | 2 | 0 | 0 | **Partial** — query compiler |
| embeddings | 1 | 1 | 0 | 0 | 0 | Complete |
| functions | 28 | 24 | 0 | 4 | 0 | **Partial** — templates, template/VCS deployments |
| graphql | 3 | 2 | 0 | 0 | 1 | Complete (1 preview) |
| locale | 8 | 8 | 0 | 0 | 0 | Complete |
| messaging | 60 | 60 | 0 | 0 | 0 | Complete |
| migrations | 16 | 16 | 0 | 0 | 0 | Complete |
| monitors | 5 | 5 | 0 | 0 | 0 | Complete |
| notifications | 2 | 2 | 0 | 0 | 0 | Complete |
| organization | 16 | 16 | 0 | 0 | 0 | Complete |
| ping | 1 | 1 | 0 | 0 | 0 | Complete |
| presences | 5 | 5 | 0 | 0 | 0 | Complete |
| project | 141 | 132 | 0 | 4 | 5 | **Partial** — SMTP, LDAP, preview video profiles |
| projects | 6 | 6 | 0 | 0 | 0 | Complete |
| proxy | 11 | 11 | 0 | 0 | 0 | Complete |
| reviews | 12 | 5 | 0 | 0 | 7 | Complete normal (7 preview) |
| sites | 27 | 23 | 0 | 4 | 0 | **Partial** — templates, template/VCS deployments |
| storage | 13 | 11 | 2 | 0 | 0 | **Partial** — zstd, antivirus |
| tablesDB | 72 | 70 | 2 | 0 | 0 | **Partial** — query compiler |
| teams | 13 | 13 | 0 | 0 | 0 | Complete |
| tokens | 5 | 5 | 0 | 0 | 0 | Complete |
| usage | 2 | 2 | 0 | 0 | 0 | Complete |
| users | 53 | 39 | 0 | 14 | 0 | **Partial** — MFA admin writes/recovery, passkey admin |
| vcs | 17 | 11 | 0 | 0 | 6 | Complete normal (6 preview) |
| vectorsDB | 31 | 29 | 2 | 0 | 0 | **Partial** — similarity search |
| videos | 25 | 0 | 0 | 0 | 25 | Preview-only |
| webhooks | 6 | 6 | 0 | 0 | 0 | Complete |
| **Total** | **789** | **703** | **16** | **26** | **44** | |

Notes on the status column:

- `reviews` has five normal methods (`listAuthors`, `listCategories`,
  `createRepository`, `updateInstallation`, `updateRepositoryStrength`) and
  seven preview-only methods. All twelve are served.
- `videos` is entirely behind the SDK-preview gate. All 25 routes are served.
- `vcs` exposes six preview-only authorize redirects; all six are served.
- `project` has five preview-only video-profile methods; all five are missing.
- `alerts`/`monitors` reads and writes are served in this snapshot. The
  per-type monitor paths used by the Console (`/v1/monitors/http`, `dns`, `tcp`,
  `smtp`) have no PHP route and no SDK method, so they are outside this count.

## Missing methods and routes (normal surface)

All 26 methods, 21 routes. The `Console audit` column says whether the same
route is already listed in [`console-api-coverage.md`](console-api-coverage.md):
`B` = project SMTP/LDAP, `C` = Functions/Sites templates, `D` = Users MFA,
`—` = **not listed there**.

| # | SDK method(s) | HTTP | Route | Rust owner | Console audit |
|---:|---|---|---|---|---|
| 1 | `project.updateSMTP` | PATCH | `/v1/project/smtp` | `crates/fullboard/worker/src/project.rs` (new `project/smtp.rs`) | B |
| 2 | `project.createSMTPTest` | POST | `/v1/project/smtp/tests` | `crates/fullboard/worker/src/project.rs` (new `project/smtp.rs`) | B |
| 3 | `project.updateLDAP` | PATCH | `/v1/project/ldap` | `crates/fullboard/worker/src/project.rs` (new `project/ldap.rs`) | B |
| 4 | `project.createLDAPTest` | POST | `/v1/project/ldap/tests` | `crates/fullboard/worker/src/project.rs` (new `project/ldap.rs`) | B |
| 5 | `functions.listTemplates` | GET | `/v1/functions/templates` | `crates/fullboard/worker/src/project/compute.rs` | C |
| 6 | `functions.getTemplate` | GET | `/v1/functions/templates/:templateId` | `crates/fullboard/worker/src/project/compute.rs` | C |
| 7 | `functions.createTemplateDeployment` | POST | `/v1/functions/:functionId/deployments/template` | `crates/fullboard/worker/src/project/compute/uploads.rs` | C |
| 8 | `functions.createVcsDeployment` | POST | `/v1/functions/:functionId/deployments/vcs` | `crates/fullboard/worker/src/project/compute/uploads.rs` | C |
| 9 | `sites.listTemplates` | GET | `/v1/sites/templates` | `crates/fullboard/worker/src/project/compute.rs` | C |
| 10 | `sites.getTemplate` | GET | `/v1/sites/templates/:templateId` | `crates/fullboard/worker/src/project/compute.rs` | C |
| 11 | `sites.createTemplateDeployment` | POST | `/v1/sites/:siteId/deployments/template` | `crates/fullboard/worker/src/project/compute/uploads.rs` | C |
| 12 | `sites.createVcsDeployment` | POST | `/v1/sites/:siteId/deployments/vcs` | `crates/fullboard/worker/src/project/compute/uploads.rs` | C |
| 13 | `users.updateMFA`, deprecated `users.updateMfa` | PATCH | `/v1/users/:userId/mfa` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) | D |
| 14 | `users.deleteMFAAuthenticator`, deprecated `users.deleteMfaAuthenticator` | DELETE | `/v1/users/:userId/mfa/authenticators/:type` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) | D |
| 15 | `users.createMFARecoveryCodes`, deprecated `users.createMfaRecoveryCodes` | PATCH | `/v1/users/:userId/mfa/recovery-codes` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) | **—** |
| 16 | `users.getMFARecoveryCodes`, deprecated `users.getMfaRecoveryCodes` | GET | `/v1/users/:userId/mfa/recovery-codes` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) | **—** |
| 17 | `users.updateMFARecoveryCodes`, deprecated `users.updateMfaRecoveryCodes` | PUT | `/v1/users/:userId/mfa/recovery-codes` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/mfa.rs`) | **—** |
| 18 | `users.listPasskeys` | GET | `/v1/users/:userId/passkeys` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/passkeys.rs`) | **—** |
| 19 | `users.getPasskey` | GET | `/v1/users/:userId/passkeys/:passkeyId` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/passkeys.rs`) | **—** |
| 20 | `users.updatePasskey` | PATCH | `/v1/users/:userId/passkeys/:passkeyId` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/passkeys.rs`) | **—** |
| 21 | `users.deletePasskey` | DELETE | `/v1/users/:userId/passkeys/:passkeyId` | `crates/fullboard/worker/src/account/users.rs` (new `account/users/passkeys.rs`) | **—** |

### New gaps not already listed in the Console audit

These are the routes a Console-first audit misses because the Console does not
call them:

- **Users MFA recovery codes** (6 methods, 3 routes). `account/mfa.rs` handles
  `/v1/account/mfa/recovery-codes`, but the admin-side
  `/v1/users/:userId/mfa/recovery-codes` family is not routed. Reference:
  [`Users/Http/Users/MFA/RecoveryCodes`](../src/Appwrite/Platform/Modules/Users/Http/Users/MFA/RecoveryCodes).
- **Users passkeys admin** (4 methods, 4 routes). `account/passkeys.rs` only
  serves `/v1/account/passkeys*`; the `/v1/users/:userId/passkeys*` variants
  are absent. Reference:
  [`Users/Http/Users/Passkeys`](../src/Appwrite/Platform/Modules/Users/Http/Users/Passkeys).
- **`project.getVideoProfile`** (preview-only, 1 route). The Console audit lists
  list/create/update/delete but not the single-resource GET. Reference:
  [`Project/Http/Project/Videos/Profiles/Get.php`](../src/Appwrite/Platform/Modules/Project/Http/Project/Videos/Profiles/Get.php).

### Console-audit entries that moved since that report

- **Monitors create/update/delete and usage monitors are now served.**
  [`crates/fullboard/worker/src/alerts.rs`](../crates/fullboard/worker/src/alerts.rs)
  now dispatches `POST /v1/monitors/:kind`, `PUT /v1/monitors/:kind/:id`, and
  `DELETE /v1/monitors/:id` in addition to the reads. The Console audit's
  section A is stale for the usage-monitor routes.
- **VCS external deployments are now served.**
  [`crates/fullboard/worker/src/vcs.rs`](../crates/fullboard/worker/src/vcs.rs)
  has a `Method::Patch` arm for
  `/v1/vcs/github/installations/:installationId/repositories/:repositoryId`.
  The Console audit's single VCS gap is stale.
- **Project video profiles remain missing but are preview-only.** They are
  hidden in normal SDK builds by the `_APP_SDK_PREVIEW` gate. The Console calls
  them through a preview surface; treat them as preview work, not a normal SDK
  regression.
- **Functions/Sites templates** are still missing exactly as the Console audit
  describes. `project/compute.rs` returns `None` for `templates`, and the
  deployment router has no `deployments/template` or `deployments/vcs` arm.

## Preview-only methods (44)

| Service | Count | Served | Missing | Where |
|---|---:|---:|---:|---|
| videos | 25 | 25 | 0 | `crates/fullboard/worker/src/videos.rs` |
| reviews | 7 | 7 | 0 | `crates/fullboard/worker/src/reviews.rs` |
| vcs authorize redirects | 6 | 6 | 0 | `crates/fullboard/worker/src/vcs.rs` |
| graphql `get` | 1 | 1 | 0 | `crates/fullboard/worker/src/graphql.rs` |
| project video profiles | 5 | 0 | 5 | `crates/fullboard/worker/src/project.rs` |

Preview-only is **not** the same as "not published": preview SDK builds expose
all 44. They are excluded from the normal totals above, not from the repository
contract.

## Partial routes and behavioral gaps

These routes exist but do not deliver the full reference contract. The counts
in the summary table include only the methods named here.

| Service | Methods counted partial | Gap | Worker code |
|---|---|---|---|
| avatars | `getPhoto`, `updatePhoto`, `deletePhoto`, `getTeamPhoto`, `updateTeamPhoto`, `deleteTeamPhoto` | Photo routes authorise with `Scope::Account` / team roles. Console/admin-mode calls made through the project SDK can be rejected by `access::require`; project-scoped photo calls need a runtime check. | `crates/fullboard/worker/src/avatars/photo.rs`, `crates/fullboard/worker/src/access.rs` |
| storage | `createFile`, `updateFile` | A bucket configured with `compression=zstd` returns 501 from the upload path; `antivirus=true` also returns 501 for single-shot uploads. `none` and `gzip` work. | `crates/fullboard/worker/src/storage/files/upload.rs`, `crates/fullboard/worker/src/storage/files/compression.rs` |
| databases | `listDocuments`, `createQuery` | `Query.regex`, `orderRandom`, joins, and aggregates return `Unsupported` (501). `search` needs a declared fulltext index. | `crates/fullboard/worker/src/database_queries.rs`, `crates/fullboard/worker/src/records.rs` |
| tablesDB | `listRows`, `createQuery` | Same query compiler. | same |
| documentsDB | `listDocuments`, `createQuery` | Same query compiler; DocumentsDB has no predefined schema. | same |
| vectorsDB | `listDocuments`, `createQuery` | Same query compiler plus **no similarity search / vector ordering**. The RFC records this as still to port. | `crates/fullboard/worker/src/records.rs`, `crates/fullboard/worker/src/database_queries.rs`, `rfc/migration-rust-cloudflare.md` §154 |

The bulk query mutations (`updateDocuments`, `deleteDocuments`,
`upsertDocuments`, and their TablesDB/DocumentsDB/VectorsDB equivalents) accept
the same `Query` values and inherit the same limits. They are not counted a
second time in the 16.

Other known degradations reported elsewhere but **not** counted as API gaps
because the route and response shape are complete:

- Usage metrics with no local source return an empty series instead of a 501
  (`crates/fullboard/worker/src/usage.rs`).
- `sites`/`functions` deployment activation, duplicate, download, and status
  routes exist; the RFC still lists residual build-artifact parity work.
- Storage `zstd` objects imported from elsewhere can be served only if they
  were stored with a supported codec; see `storage/files/compression.rs`.

## GraphQL-only and deprecated methods

### GraphQL

The worker serves three published GraphQL methods:

| SDK method | HTTP | Route | Worker | Status |
|---|---|---|---|---|
| `graphql.query` | POST | `/v1/graphql` | `crates/fullboard/worker/src/graphql.rs` | Served |
| `graphql.mutation` | POST | `/v1/graphql/mutation` | `crates/fullboard/worker/src/graphql.rs` | Served |
| `graphql.get` | GET | `/v1/graphql` | `crates/fullboard/worker/src/graphql.rs` | Served; preview-only |

The GraphQL schema is generated from PHP `Method` metadata by
`crates/fullboard/worker/build/graphql.rs` (723 routes, 6 unresolved blocks at
snapshot). Every field resolves through `dispatch_rest`, so a field whose
backing REST route is missing fails at resolve time rather than being absent
from the schema. Fields advertised for the missing routes above include:

| GraphQL field | Backing route | Worker result |
|---|---|---|
| `functionsListTemplates` | `GET /v1/functions/templates` | 404 at resolve |
| `functionsGetTemplate` | `GET /v1/functions/templates/:id` | 404 at resolve |
| `functionsCreateTemplateDeployment` | `POST /v1/functions/:id/deployments/template` | 404 at resolve |
| `sitesListTemplates` | `GET /v1/sites/templates` | 404 at resolve |
| `sitesGetTemplate` | `GET /v1/sites/templates/:id` | 404 at resolve |
| `sitesCreateTemplateDeployment` | `POST /v1/sites/:id/deployments/template` | 404 at resolve |
| `projectUpdateSMTP` | `PATCH /v1/project/smtp` | 404 at resolve |
| `projectCreateSMTPTest` | `POST /v1/project/smtp/tests` | 404 at resolve |
| `projectUpdateLDAP` | `PATCH /v1/project/ldap` | 404 at resolve |
| `projectCreateLDAPTest` | `POST /v1/project/ldap/tests` | 404 at resolve |
| `usersUpdateMFA` | `PATCH /v1/users/:id/mfa` | 404 at resolve |
| `usersDeleteMFAAuthenticator` | `DELETE /v1/users/:id/mfa/authenticators/:type` | 404 at resolve |
| `usersCreateMFARecoveryCodes` | `PATCH /v1/users/:id/mfa/recovery-codes` | 404 at resolve |
| `usersGetMFARecoveryCodes` | `GET /v1/users/:id/mfa/recovery-codes` | 404 at resolve |
| `usersUpdateMFARecoveryCodes` | `PUT /v1/users/:id/mfa/recovery-codes` | 404 at resolve |
| `usersListPasskeys` | `GET /v1/users/:id/passkeys` | 404 at resolve |
| `usersGetPasskey` | `GET /v1/users/:id/passkeys/:passkeyId` | 404 at resolve |
| `usersUpdatePasskey` | `PATCH /v1/users/:id/passkeys/:passkeyId` | 404 at resolve |
| `usersDeletePasskey` | `DELETE /v1/users/:id/passkeys/:passkeyId` | 404 at resolve |
| `projectListVideoProfiles` | `GET /v1/project/videos/profiles` | 404 at resolve (preview) |
| `projectGetVideoProfile` | `GET /v1/project/videos/profiles/:id` | 404 at resolve (preview) |
| `projectCreateVideoProfile` | `POST /v1/project/videos/profiles` | 404 at resolve (preview) |
| `projectUpdateVideoProfile` | `PATCH /v1/project/videos/profiles/:id` | 404 at resolve (preview) |
| `projectDeleteVideoProfile` | `DELETE /v1/project/videos/profiles/:id` | 404 at resolve (preview) |

`functionsCreateVcsDeployment` / `sitesCreateVcsDeployment` are not in the
generated metadata at this snapshot, so they are not advertised as GraphQL
fields even though the REST methods are published. That is a metadata gap, not
a Worker route.

No GraphQL method is intentionally excluded from the Worker.

### Deprecated

The lock publishes **101 deprecated methods**:

| Service | Deprecated methods | Served | Missing |
|---|---:|---:|---:|
| databases (legacy aliases) | 72 | 72 | 0 |
| account (MFA / verification aliases) | 13 | 13 | 0 |
| messaging (APNS/FCM/SMS/SMTP aliases) | 8 | 8 | 0 |
| users (MFA aliases) | 6 | 1 | 5 |
| tablesDB | 2 | 2 | 0 |

Deprecated methods are **not** intentionally excluded. They remain in the SDK
and in the Worker. The five missing deprecated names are exactly the aliases of
the missing Users MFA routes: `users.createMfaRecoveryCodes`,
`users.getMfaRecoveryCodes`, `users.updateMfaRecoveryCodes`,
`users.deleteMfaAuthenticator`, and `users.updateMfa`.

The 72 `databases.*` methods are deprecated in favor of `tablesDB.*` but are
fully routed; they are the largest legacy block in the published surface.

## Top 25 gaps ranked by SDK usage / risk

The lock has no telemetry, so this is a **qualitative** ranking. It uses three
inputs: platform breadth (a `server` SDK method can be called by every backend;
a `console`-only method is narrower), Console call sites recorded in
[`console-api-coverage.md`](console-api-coverage.md), and the cost of the gap
(security/admin, core creation flow, data correctness).

| # | Gap | Methods | Platforms | Why it ranks here | Rust owner |
|---:|---|---:|---|---|---|
| 1 | `functions.createTemplateDeployment` | 1 | console, server | Blocks creating a function from the template catalog end to end; Console creation view calls it. | `project/compute/uploads.rs` |
| 2 | `functions.createVcsDeployment` | 1 | console, server | Blocks Git/VCS-driven function creation. | `project/compute/uploads.rs` |
| 3 | `sites.createTemplateDeployment` | 1 | console, server | Same flow for Sites. | `project/compute/uploads.rs` |
| 4 | `sites.createVcsDeployment` | 1 | console, server | Same flow for Sites. | `project/compute/uploads.rs` |
| 5 | `project.updateSMTP` | 1 | console, server | Project email delivery cannot be configured; Console SMTP save 404s. | `project.rs` / `project/smtp.rs` |
| 6 | `project.createSMTPTest` | 1 | console, server | SMTP test button 404s after the missing update. | `project.rs` / `project/smtp.rs` |
| 7 | `project.updateLDAP` | 1 | console, server | Enterprise directory sign-in cannot be configured. | `project.rs` / `project/ldap.rs` |
| 8 | `project.createLDAPTest` | 1 | console, server | LDAP test button 404s. | `project.rs` / `project/ldap.rs` |
| 9 | `users.updateMFA` (+ alias) | 2 | console, server | Admin cannot require/relax MFA for a user; security-sensitive. | `account/users.rs` |
| 10 | `users.deleteMFAAuthenticator` (+ alias) | 2 | console, server | Admin cannot remove a compromised factor. | `account/users.rs` |
| 11 | `users.updateMFARecoveryCodes` (+ alias) | 2 | console, server | Recovery-code rotation is unavailable to admins. | `account/users.rs` |
| 12 | `users.createMFARecoveryCodes` (+ alias) | 2 | console, server | Admin cannot issue recovery codes. | `account/users.rs` |
| 13 | `users.getMFARecoveryCodes` (+ alias) | 2 | console, server | Admin cannot inspect recovery codes. | `account/users.rs` |
| 14 | `users.deletePasskey` | 1 | console, server | Admin cannot revoke a user's passkey. | `account/users.rs` |
| 15 | `users.updatePasskey` | 1 | console, server | Admin cannot rename/update a passkey. | `account/users.rs` |
| 16 | `users.getPasskey` | 1 | console, server | Admin cannot read a specific passkey. | `account/users.rs` |
| 17 | `users.listPasskeys` | 1 | console, server | No admin inventory of a user's passkeys. | `account/users.rs` |
| 18 | `functions.listTemplates` | 1 | console | Template catalog list is empty in the Console (the SDK method is console-only). | `project/compute.rs` |
| 19 | `functions.getTemplate` | 1 | console | Template detail 404s. | `project/compute.rs` |
| 20 | `sites.listTemplates` | 1 | console | Same catalog gap for Sites. | `project/compute.rs` |
| 21 | `sites.getTemplate` | 1 | console | Same detail gap for Sites. | `project/compute.rs` |
| 22 | VectorsDB similarity search | 2 partial | client, server, console | `createQuery` / `listDocuments` cannot sort or search by vector distance; the core VectorsDB use case degrades to scalar filters. | `records.rs`, `database_queries.rs` |
| 23 | Query regex / joins / aggregates | 8 partial (2 per DB service) | client, server, console | `Query.regex`, `orderRandom`, joins, aggregates return 501; filters behave differently from the reference. | `database_queries.rs` |
| 24 | Storage zstd / antivirus | 2 partial | client, server, console | Uploads to buckets configured with `zstd` or antivirus return 501. | `storage/files/upload.rs` |
| 25 | Project video profiles | 5 (preview) | console, server (preview) | Preview-only; the Console video encoding screen has no CRUD. Kept last because normal SDK builds hide the feature. | `project.rs` / `project/videos.rs` |

Not in the top 25 but visible above: the six Avatars photo methods are served
with a narrower auth path; they are a runtime-verification item rather than a
missing route.

## Re-check

```sh
# Published method inventory
python3 - <<'PY'
import json
d = json.load(open('app/config/sdks/parameters.lock.json'))
u = set().union(*[set(v) for v in d.values()])
print(len(u), sorted({k.split('.')[0] for k in u}))
PY

# Missing-route literals (all should stay at 0 while these gaps are open)
for p in /v1/project/smtp /v1/project/ldap /v1/project/videos/profiles \
         /v1/functions/templates /v1/sites/templates \
         deployments/template deployments/vcs; do
  printf '%s: ' "$p"
  grep -rl -- "$p" crates/fullboard/worker/src | wc -l
done

# Worker dispatch
sed -n '120,285p' crates/fullboard/worker/src/lib.rs

# Snapshot used by this report
git rev-parse HEAD
find crates/fullboard/worker/src -name '*.rs' -print0 | sort -z | xargs -0 cat | sha256sum
```

## Caveats

- Counts are **route-level**, not a runtime parity measurement. A served route
  can still differ in validation, response fields, events, or scopes; those
  differences are tracked in [`e2e-coverage.md`](e2e-coverage.md) and
  [`migration-status.md`](migration-status.md).
- The Worker tree was being edited during the audit and changed SHA-256 several
  times. Re-run the commands above before acting on a specific line number.
- `public/sdk/**` and `app/config/specs/**` do not exist in this repository.
  The published method list comes from the parameter lock and PHP actions, not
  from a committed OpenAPI document. A future audit should regenerate the
  OpenAPI spec and compare it against the lock before trusting a count.
- Cloud-only services cannot be implemented from this reference. They are
  named in the Console audit and deliberately absent from every table here.