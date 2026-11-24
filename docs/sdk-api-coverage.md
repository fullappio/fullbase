# SDK → Rust Worker API coverage

Read-only audit of the **published SDK surface** against the routes served by
`crates/fullboard/worker`. The Console-only audit in
[`console-api-coverage.md`](console-api-coverage.md) is a separate view: it
counts `apps/console` call sites and deliberately ignores SDK methods the
Console never calls. This report covers every method the SDK specs publish.

- **Snapshot:** refreshed 2026-11-24T23:34Z at `HEAD 2c71ca4376`. The worker tree is
  still being modified, so counts describe this snapshot only.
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
3. Resolve the runtime-expression `Method` blocks (65 OAuth2 provider updates,
   six VCS authorize actions, two bulk create methods) from their declaring
   subclasses.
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
  actions are the authoritative route inventory.
- `notifications.getLogo` is declared as a `MethodType::LOCATION` action and is
  absent from every SDK platform lock. It is reported here but **not counted**
  in the published totals.
- GraphQL metadata was read from the generated
  `target/debug/build/fullboard-worker-*/out/graphql-metadata.json`. It listed
  723 routes and 6 unresolved blocks at the previous snapshot; the schema is
  regenerated at build time.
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
| Served (normal) | 731 |
| Partial (normal) | 14 |
| Missing (normal) | **0** |
| Preview-only methods (separate surface) | 44 |
| Preview-only with a Worker route | 44 |
| Preview-only without a Worker route | 0 |
| Normal methods with full route handling (served + partial) | 745 / 745 (100%) |
| Normal methods fully served | 731 / 745 (98.1%) |
| All locked methods with a Worker route (incl. preview) | 789 / 789 (100%) |

The normal missing total is **0**, down from 26 methods across 21 routes. Of the
26 formerly missing methods, 22 are now fully served and 4 are **partial**:
`project.createSMTPTest` and `project.createLDAPTest` return 501 because no
SMTP/LDAP transport exists, and `functions.createTemplateDeployment` /
`sites.createTemplateDeployment` return 501 when the target is a connected
repository (the open-runtimes jobs service is unavailable).

The preview surface is fully routed: the five project video-profile methods
that were missing are served in `project/videos.rs`.

## Summary by service

`Methods` is the full lock count. `Served`, `Partial`, and `Missing` count the
normal-build surface only; `Preview` is the number hidden in normal builds.
`Methods = Served + Partial + Missing + Preview`.

| Service | Methods | Served | Partial | Missing | Preview | Status |
|---|---:|---:|---:|---:|---:|---|
| account | 77 | 77 | 0 | 0 | 0 | Complete |
| advisor | 5 | 5 | 0 | 0 | 0 | Complete |
| alerts | 3 | 3 | 0 | 0 | 0 | Complete |
| avatars | 14 | 14 | 0 | 0 | 0 | Complete — project-scoped photo auth implemented |
| console | 6 | 6 | 0 | 0 | 0 | Complete |
| databases | 72 | 70 | 2 | 0 | 0 | **Partial** — query compiler |
| documentsDB | 33 | 31 | 2 | 0 | 0 | **Partial** — query compiler |
| embeddings | 1 | 1 | 0 | 0 | 0 | Complete |
| functions | 28 | 27 | 1 | 0 | 0 | **Partial** — connected-repo template deployment |
| graphql | 3 | 2 | 0 | 0 | 1 | Complete (1 preview) |
| locale | 8 | 8 | 0 | 0 | 0 | Complete |
| messaging | 60 | 60 | 0 | 0 | 0 | Complete |
| migrations | 16 | 16 | 0 | 0 | 0 | Complete |
| monitors | 5 | 5 | 0 | 0 | 0 | Complete — writes served |
| notifications | 2 | 2 | 0 | 0 | 0 | Complete |
| organization | 16 | 16 | 0 | 0 | 0 | Complete |
| ping | 1 | 1 | 0 | 0 | 0 | Complete |
| presences | 5 | 5 | 0 | 0 | 0 | Complete |
| project | 141 | 134 | 2 | 0 | 5 | **Partial** — SMTP/LDAP tests 501 |
| projects | 6 | 6 | 0 | 0 | 0 | Complete |
| proxy | 11 | 11 | 0 | 0 | 0 | Complete |
| reviews | 12 | 5 | 0 | 0 | 7 | Complete normal (7 preview) |
| sites | 27 | 26 | 1 | 0 | 0 | **Partial** — connected-repo template deployment |
| storage | 13 | 11 | 2 | 0 | 0 | **Partial** — zstd, antivirus |
| tablesDB | 72 | 70 | 2 | 0 | 0 | **Partial** — query compiler |
| teams | 13 | 13 | 0 | 0 | 0 | Complete |
| tokens | 5 | 5 | 0 | 0 | 0 | Complete |
| usage | 2 | 2 | 0 | 0 | 0 | Complete |
| users | 53 | 53 | 0 | 0 | 0 | Complete — admin MFA/passkeys served |
| vcs | 17 | 11 | 0 | 0 | 6 | Complete normal (6 preview) — external deployments served |
| vectorsDB | 31 | 29 | 2 | 0 | 0 | **Partial** — query compiler |
| videos | 25 | 0 | 0 | 0 | 25 | Preview-only — all served |
| webhooks | 6 | 6 | 0 | 0 | 0 | Complete |
| **Total** | **789** | **731** | **14** | **0** | **44** | |

Notes on the status column:

- `reviews` has five normal methods (`listAuthors`, `listCategories`,
  `createRepository`, `updateInstallation`, `updateRepositoryStrength`) and
  seven preview-only methods. All twelve are served.
- `videos` is entirely behind the SDK-preview gate. All 25 routes are served;
  there is no transcoder, so generated renditions stay pending.
- `vcs` exposes six preview-only authorize redirects; all six are served.
  The normal surface includes external deployments, which is now a `Patch` arm.
- `project` has five preview-only video-profile methods; all five are served.
- `avatars` photo methods are served for project sessions, project API keys and
  console admin mode. `fixtures/avatars-proof.mjs` covers the matrix but was not
  run in this audit.
- `functions`/`sites` template **catalog** routes and VCS deployments are fully
  served. Only the template-into-connected-repository path is partial (501).
- `alerts`/`monitors` reads and writes are served in this snapshot. The
  per-type monitor paths used by the Console (`/v1/monitors/http`, `dns`, `tcp`,
  `smtp`) have no PHP route and no SDK method, so they are outside this count.

## Routes now served (the former 26 missing methods)

All 21 routes have a dispatcher arm in the current tree. `Served`/`Partial` is
the SDK classification; `Partial` rows have a 501 on the named input path.

| # | SDK method(s) | HTTP | Route | Rust owner | Status |
|---:|---|---|---|---|---|
| 1 | `project.updateSMTP` | PATCH | `/v1/project/smtp` | `project/smtp.rs` | Served |
| 2 | `project.createSMTPTest` | POST | `/v1/project/smtp/tests` | `project/smtp.rs` | **Partial — 501** |
| 3 | `project.updateLDAP` | PATCH | `/v1/project/ldap` | `project/ldap.rs` | Served |
| 4 | `project.createLDAPTest` | POST | `/v1/project/ldap/tests` | `project/ldap.rs` | **Partial — 501** |
| 5 | `functions.listTemplates` | GET | `/v1/functions/templates` | `project/compute/templates.rs` | Served |
| 6 | `functions.getTemplate` | GET | `/v1/functions/templates/:templateId` | `project/compute/templates.rs` | Served |
| 7 | `functions.createTemplateDeployment` | POST | `/v1/functions/:functionId/deployments/template` | `project/compute/remote.rs` | **Partial — connected repo 501** |
| 8 | `functions.createVcsDeployment` | POST | `/v1/functions/:functionId/deployments/vcs` | `project/compute/remote.rs` | Served |
| 9 | `sites.listTemplates` | GET | `/v1/sites/templates` | `project/compute/templates.rs` | Served |
| 10 | `sites.getTemplate` | GET | `/v1/sites/templates/:templateId` | `project/compute/templates.rs` | Served |
| 11 | `sites.createTemplateDeployment` | POST | `/v1/sites/:siteId/deployments/template` | `project/compute/remote.rs` | **Partial — connected repo 501** |
| 12 | `sites.createVcsDeployment` | POST | `/v1/sites/:siteId/deployments/vcs` | `project/compute/remote.rs` | Served |
| 13 | `users.updateMFA`, deprecated `users.updateMfa` | PATCH | `/v1/users/:userId/mfa` | `account/users/mfa.rs` | Served |
| 14 | `users.deleteMFAAuthenticator`, deprecated `users.deleteMfaAuthenticator` | DELETE | `/v1/users/:userId/mfa/authenticators/:type` | `account/users/mfa.rs` | Served |
| 15 | `users.createMFARecoveryCodes`, deprecated `users.createMfaRecoveryCodes` | PATCH | `/v1/users/:userId/mfa/recovery-codes` | `account/users/mfa.rs` | Served |
| 16 | `users.getMFARecoveryCodes`, deprecated `users.getMfaRecoveryCodes` | GET | `/v1/users/:userId/mfa/recovery-codes` | `account/users/mfa.rs` | Served |
| 17 | `users.updateMFARecoveryCodes`, deprecated `users.updateMfaRecoveryCodes` | PUT | `/v1/users/:userId/mfa/recovery-codes` | `account/users/mfa.rs` | Served |
| 18 | `users.listPasskeys` | GET | `/v1/users/:userId/passkeys` | `account/users/passkeys.rs` | Served |
| 19 | `users.getPasskey` | GET | `/v1/users/:userId/passkeys/:passkeyId` | `account/users/passkeys.rs` | Served |
| 20 | `users.updatePasskey` | PATCH | `/v1/users/:userId/passkeys/:passkeyId` | `account/users/passkeys.rs` | Served |
| 21 | `users.deletePasskey` | DELETE | `/v1/users/:userId/passkeys/:passkeyId` | `account/users/passkeys.rs` | Served |

Count: 26 methods. 22 served + 4 partial. The five deprecated Users aliases
(`updateMfa`, `deleteMfaAuthenticator`, `createMfaRecoveryCodes`,
`getMfaRecoveryCodes`, `updateMfaRecoveryCodes`) are included in the method
count and are served by the same routes.

### Routes a Console-first audit missed

These were not in `console-api-coverage.md` because the Console never calls them.
All are now served:

- **Users MFA recovery codes** (6 methods, 3 routes). `/v1/users/:userId/mfa/recovery-codes`
  is routed by `account/users/mfa.rs`. Reference:
  [`Users/Http/Users/MFA/RecoveryCodes`](../src/Appwrite/Platform/Modules/Users/Http/Users/MFA/RecoveryCodes).
- **Users passkeys admin** (4 methods, 4 routes). `/v1/users/:userId/passkeys*`
  is routed by `account/users/passkeys.rs`; passkey registration remains the
  account self-service flow. Reference:
  [`Users/Http/Users/Passkeys`](../src/Appwrite/Platform/Modules/Users/Http/Users/Passkeys).
- **`project.getVideoProfile`** (preview-only, 1 route). Routed by
  `project/videos.rs`. Reference:
  [`Project/Http/Project/Videos/Profiles/Get.php`](../src/Appwrite/Platform/Modules/Project/Http/Project/Videos/Profiles/Get.php).

### Changes since the previous SDK snapshot

- **Monitors create/update/delete and usage monitors are served.**
  `alerts.rs` dispatches `POST /v1/monitors/:kind`, `PUT /v1/monitors/:kind/:id`,
  and `DELETE /v1/monitors/:id` in addition to the reads.
- **VCS external deployments are served.** `vcs.rs` has a `Method::Patch` arm
  for `/v1/vcs/github/installations/:installationId/repositories/:repositoryId`.
- **Project SMTP, LDAP and video profiles are served.** The updates are complete;
  the SMTP/LDAP *tests* return 501. Video profiles are preview-only.
- **Functions/Sites templates and deployments are served.** `project/compute.rs`
  no longer returns `None` for `templates`; `remote.rs` has template and VCS
  deployment handlers. The template-into-connected-repository sub-case is 501.
- **Users MFA admin writes/recovery and passkeys are served.**
  `account/users/{mfa,passkeys}.rs` cover the 14 formerly missing methods.

## Preview-only methods (44)

| Service | Count | Served | Missing | Where |
|---|---:|---:|---:|---|
| videos | 25 | 25 | 0 | `crates/fullboard/worker/src/videos.rs` |
| reviews | 7 | 7 | 0 | `crates/fullboard/worker/src/reviews.rs` |
| vcs authorize redirects | 6 | 6 | 0 | `crates/fullboard/worker/src/vcs.rs` |
| graphql `get` | 1 | 1 | 0 | `crates/fullboard/worker/src/graphql.rs` |
| project video profiles | 5 | 5 | 0 | `crates/fullboard/worker/src/project/videos.rs` |
| **Total** | **44** | **44** | **0** | |

Preview-only is **not** the same as "not published": preview SDK builds expose
all 44. They are excluded from the normal totals above, not from the repository
contract.

## Partial routes and behavioural gaps

These routes exist but do not deliver the full reference contract. The counts
in the summary table include only the methods named here (14).

| Service | Methods counted partial | Gap | Worker code |
|---|---|---|---|
| storage | `createFile`, `updateFile` | A bucket configured with `compression=zstd` returns 501 from the upload path; `antivirus=true` also returns 501 for single-shot uploads. `none` and `gzip` work. | `storage/files/upload.rs`, `storage/files/compression.rs` |
| databases | `listDocuments`, `createQuery` | `join`/`innerJoin` existence filters and `count`/`countDistinct`/`sum`/`avg`/`min`/`max` with `groupBy`/`having` are compiled for record lists. `Query.regex`, `orderRandom`, `groupByTimeBucket`, left/outer joins, joined projection and aggregate-with-relation shapes return `Unsupported` (501). `search` needs a declared fulltext index. | `database_queries.rs`, `records.rs` |
| tablesDB | `listRows`, `createQuery` | Same query compiler. | same |
| documentsDB | `listDocuments`, `createQuery` | Same query compiler; DocumentsDB has no predefined schema. | same |
| vectorsDB | `listDocuments`, `createQuery` | Same query compiler. Vector similarity ordering (cosine/euclidean) is implemented and proofed by `database-aggregate-vector-proof.mjs`; vector combined with joins or shaped results still returns 501. | `records.rs`, `database_queries.rs` |
| project | `createSMTPTest`, `createLDAPTest` | Both return 501: no SMTP/LDAP transport exists. `updateSMTP`/`updateLDAP` store configuration, but mail delivery and LDAP authentication are not wired. | `project/smtp.rs`, `project/ldap.rs` |
| functions | `createTemplateDeployment` | 501 when the target function is connected to a repository (`providerRepositoryId` set); the open-runtimes jobs service is unavailable. The unconnected template path works. | `project/compute/remote.rs` |
| sites | `createTemplateDeployment` | Same connected-repository 501. | `project/compute/remote.rs` |

The bulk query mutations (`updateDocuments`, `deleteDocuments`,
`upsertDocuments`, and their TablesDB/DocumentsDB/VectorsDB equivalents) accept
the same `Query` values and inherit the same limits. They are not counted a
second time in the 14.

Other known degradations reported elsewhere but **not** counted as API gaps
because the route and response shape are complete:

- Usage metrics with no local source return an empty series instead of a 501
  (`crates/fullboard/worker/src/usage.rs`).
- `sites`/`functions` deployment activation, duplicate, download, and status
  routes exist; deployment retention and screenshot capture are absent.
- VCS deployment creation exists, but the native jobs event is a signed no-op,
  so a push does not apply a remote build result.
- Monitors are writable, but no Cron call site evaluates them on a schedule.
- Storage `zstd` objects imported from elsewhere can be served only if they
  were stored with a supported codec; see `storage/files/compression.rs`.
- The video profile/rendition routes work, but no transcoder exists.

## GraphQL-only and deprecated methods

### GraphQL

The worker serves three published GraphQL methods:

| SDK method | HTTP | Route | Worker | Status |
|---|---|---|---|---|
| `graphql.query` | POST | `/v1/graphql` | `crates/fullboard/worker/src/graphql.rs` | Served |
| `graphql.mutation` | POST | `/v1/graphql/mutation` | `crates/fullboard/worker/src/graphql.rs` | Served |
| `graphql.get` | GET | `/v1/graphql` | `crates/fullboard/worker/src/graphql.rs` | Served; preview-only |

The GraphQL schema is generated from PHP `Method` metadata by
`crates/fullboard/worker/build/graphql.rs`. Every field resolves through
`dispatch_rest`, so a field whose backing REST route is missing fails at resolve
time rather than being absent from the schema.

The fields that previously resolved to 404 now have backing REST routes:
`monitorsDeleteMonitor`, `monitorsCreateUsageMonitor`,
`monitorsUpdateUsageMonitor`, `sitesListTemplates`, `sitesGetTemplate`,
`sitesCreateTemplateDeployment`, `sitesCreateVcsDeployment`,
`functionsListTemplates`, `functionsGetTemplate`,
`functionsCreateTemplateDeployment`, `functionsCreateVcsDeployment`,
`projectUpdateSMTP`, `projectCreateSMTPTest`, `projectUpdateLDAP`,
`projectCreateLDAPTest`, `projectListVideoProfiles`, `projectGetVideoProfile`,
`projectCreateVideoProfile`, `projectUpdateVideoProfile`,
`projectDeleteVideoProfile`, `usersUpdateMFA`, `usersDeleteMFAAuthenticator`,
`usersCreateMFARecoveryCodes`, `usersGetMFARecoveryCodes`,
`usersUpdateMFARecoveryCodes`, `usersListPasskeys`, `usersGetPasskey`,
`usersUpdatePasskey`, `usersDeletePasskey` and `vcsUpdateExternalDeployments`.

The SMTP/LDAP test fields and the connected-repository template deployment
fields inherit the 501s described above.

`functionsCreateVcsDeployment` / `sitesCreateVcsDeployment` are not in the
generated metadata at the previous snapshot, so they were not advertised as
GraphQL fields even though the REST methods are published. That is a metadata
gap, not a Worker route. No GraphQL method is intentionally excluded from the
Worker.

### Deprecated

The lock publishes **101 deprecated methods**:

| Service | Deprecated methods | Served | Missing |
|---|---:|---:|---:|
| databases (legacy aliases) | 72 | 72 | 0 |
| account (MFA / verification aliases) | 13 | 13 | 0 |
| messaging (APNS/FCM/SMS/SMTP aliases) | 8 | 8 | 0 |
| users (MFA aliases) | 6 | 6 | 0 |
| tablesDB | 2 | 2 | 0 |
| **Total** | **101** | **101** | **0** |

Deprecated methods are **not** intentionally excluded. They remain in the SDK
and in the Worker. The five Users aliases that were missing at the previous
snapshot (`users.updateMfa`, `users.deleteMfaAuthenticator`,
`users.createMfaRecoveryCodes`, `users.getMfaRecoveryCodes`,
`users.updateMfaRecoveryCodes`) are now served by the same routes as their
non-deprecated names.

The 72 `databases.*` methods are deprecated in favor of `tablesDB.*` but are
fully routed; they are the largest legacy block in the published surface.

## Remaining gaps ranked by SDK usage / risk

The lock has no telemetry, so this is a **qualitative** ranking. It uses platform
breadth, Console call sites and the cost of the gap. The route-level missing
count is zero; every row below is a behavioural or partial route.

| # | Gap | Methods | Platforms | Why it ranks here | Rust owner |
|---:|---|---:|---|---|---|
| 1 | Query regex/left joins/random order | 8 partial (2 per DB service) | client, server, console | `Query.regex`, `orderRandom`, `groupByTimeBucket`, left/outer joins and joined projection return 501. Inner joins on record lists, aggregates and vector similarity are proofed; aggregate-with-relation shapes remain 501. | `database_queries.rs` |
| 2 | VectorsDB vector + join/shaped bounds | 2 partial | client, server, console | Cosine/euclidean ordering works; a vector query combined with joins or shaped results returns 501 | `records.rs`, `database_queries.rs` |
| 3 | Storage zstd / antivirus | 2 partial | client, server, console | Uploads to buckets configured with `zstd` or antivirus return 501 | `storage/files/upload.rs` |
| 4 | Project SMTP test | 1 partial | console, server | Test button 501s; custom SMTP settings do not affect mail delivery | `project/smtp.rs` |
| 5 | Project LDAP test | 1 partial | console, server | Test button 501s; directory sign-in is a stub | `project/ldap.rs` |
| 6 | Function template deployment into a connected repository | 1 partial | console, server | Connected-repo template create 501s; unconnected path works | `project/compute/remote.rs` |
| 7 | Site template deployment into a connected repository | 1 partial | console, server | Same connected-repo 501 | `project/compute/remote.rs` |
| 8 | S3 multipart/signed copy/folder markers | not an SDK method | server (S3 clients) | Simple PUT/GET/HEAD/DELETE/copy work; multipart, copy-source and folder markers return 501 | `s3.rs` |
| 9 | Realtime console tail | not an SDK method | console | `console.tail*` is rejected; no tail authorization/termination | `realtime/protocol.rs` |
| 10 | Deployment retention and screenshots | not an SDK method | console, server | Old deployments are not pruned; screenshots do not refresh | no retention service |
| 11 | Monitor evaluation | not an SDK method | console | Monitor writes are served, but no Cron call evaluates them | `alerts.rs` |
| 12 | VCS build-result application | not an SDK method | console, server | Deployment is created; the signed jobs event is a no-op | `project/compute/jobs.rs` |
| 13 | Video transcoding | not an SDK method | console, server | Profiles/renditions exist; renditions stay pending | no transcoder |
| 14 | Usage unsourced metrics | not an SDK method | console, server | Empty series instead of 501 | `usage.rs` |

## Re-check

```sh
# Published method inventory
python3 - <<'PY'
import json
d = json.load(open('app/config/sdks/parameters.lock.json'))
u = set().union(*[set(v) for v in d.values()])
print(len(u), sorted({k.split('.')[0] for k in u}))
PY

# Former missing-route literals: each must resolve to a worker arm now
for p in /v1/project/smtp /v1/project/ldap /v1/project/videos/profiles \
         /v1/functions/templates /v1/sites/templates \
         deployments/template deployments/vcs \
         mfa/recovery-codes mfa/authenticators passkeys; do
  printf '%s: ' "$p"
  grep -rl -- "$p" crates/fullboard/worker/src | wc -l
done

# Expected partial paths
grep -n '501' crates/fullboard/worker/src/project/smtp.rs \
  crates/fullboard/worker/src/project/ldap.rs \
  crates/fullboard/worker/src/project/compute/remote.rs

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
- The Worker tree was being edited during the refresh. Re-run the commands
  above before acting on a specific line number.
- `public/sdk/**` and `app/config/specs/**` do not exist in this repository.
  The published method list comes from the parameter lock and PHP actions, not
  from a committed OpenAPI document. A future audit should regenerate the
  OpenAPI spec and compare it against the lock before trusting a count.
- Cloud-only services cannot be implemented from this reference. They are
  named in the Console audit and deliberately absent from every table here.