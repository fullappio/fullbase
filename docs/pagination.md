# Pagination and cursor conformance

Read-only audit of list pagination in the Rust Worker, compared with the PHP reference
in this repository and the pinned `utopia-php/database` commit
`74a59b3daab80f23b56c3630edd2a63a581dcb84` (the commit
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) links for the
reference selection path).

- **Snapshot:** `HEAD 092b41cc2521b020eb50c5f5c100064b1352ebe4`, 2026-11-24.
  The working tree was dirty during the audit (another process was changing
  `database_queries.rs` and others). Line numbers describe the snapshot read here.
- **Method:** static source analysis. No Worker was built, deployed or called; no
  database was written. This document changes nothing else: no code, config,
  scenario, RFC or existing doc was modified.
- **No secrets:** none reproduced.

## 1. Reference contract

The reference list path is `Database::find()` plus the per-service `XList` action.

| Concern | Reference | Source |
|---|---|---|
| Default page size | 25 for `find()`; video profiles/captions/renditions and project keys override it | `packages/query/src/Query.php`, per-service `XList` |
| Maximum page size | `Query\Limit` validator defaults to `PHP_INT_MAX`; `APP_LIMIT_COUNT` caps only the reported total at 5000 | `src/Appwrite/Utopia/Database/Validator/Queries/Base.php:83-93`, `app/init/constants.php:32` |
| `offset` | Any value ≥ 0, applied after filters; first `offset` query wins | `Query::groupByType()` |
| Cursor | `cursorAfter`/`cursorBefore` value is a string ID **or a `Document` with an `$id`**; first cursor wins | `Utopia\Database\Validator\Query\Cursor` |
| Cursor lookup | The service reads the cursor document independently of the current filters, then sets it as the order anchor; a missing cursor is `general_cursor_not_found` **HTTP 400** | e.g. `Users/Http/Users/XList.php:58-72`; `app/config/errors.php:117-121` |
| Cursor + offset | Both are passed through; `offset` still applies to the paginated read | `Database::find()` |
| `total` | Count honours filters only. Order, limit, offset and cursor are ignored. `total=false` returns 0 without counting. | `Database::count()` docblock |
| `total` error | The action's `Boolean` parameter rejects an invalid value as `general_argument_invalid` before the query runs | per-service `XList` `param('total', …, new Boolean())` |
| Tie-break | `addTieBreaks()` appends `$sequence` when the order has no unique key; direction follows `$createdAt`/`$updatedAt` or is ASC. The log/execution store appends `$sequence` then `$id`. | `Utopia\Database\Trait\Documents::addTieBreaks()`, `src/Appwrite/Execution/Store.php:601-631` |
| `select` | Only where the collection validator allows it; internal `$…` attributes are always preserved | `Base::isSelectQueryAllowed()`, `applySelectFiltersToDocuments()` |
| Invalid order/filter | `400 general_query_invalid` with the validator description appended | `GENERAL_QUERY_INVALID` wrappers in each `XList` |
| Null order value during cursor | `400 database_query_order_null` naming the attribute | `OrderException` handlers |

## 2. Inventory

**86 GraphQL list fields** are generated from the SDK metadata
(`target/debug/build/fullboard-worker-*/out/graphql-metadata.json`). Four of them are
single-document reads that merely accept `queries` (`…/documents/:documentId`,
`…/rows/:rowId`); the other **82 are list routes with a `queries` argument**.
Another **21 list routes return an array without a `queries` argument**
(sessions, review authors/categories, console catalogues, compute templates and
descriptors, locale catalogues, S3). Three POST `…/documents/query` / `…/rows/query`
routes reuse the documents/rows list handler. That is **103 REST list routes** and
**106 list route handlers** in scope.

### 2.1 Query-bearing list routes (82)

| Area | Routes | Handler / engine | Default · max · total cap |
|---|---|---|---|
| Databases and collections | `GET /v1/databases`, `/v1/databases/:db/collections`, `…/attributes`, `…/indexes` | `databases.rs`, `collections.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Legacy documents | `GET /v1/databases/:db/collections/:collection/documents` | `records.rs` → `catalog_page` | 25 · 5000 · 5000 |
| DocumentsDB | `/v1/documentsdb`, `…/collections`, `…/documents`, `…/indexes`, `/v1/documentsdb/transactions` | same as above | 25 · 5000 · 5000 |
| TablesDB | `/v1/tablesdb`, `…/tables`, `…/columns`, `…/indexes`, `…/rows`, `/v1/tablesdb/transactions` | same | 25 · 5000 · 5000 |
| VectorsDB | `/v1/vectorsdb`, `…/collections`, `…/documents`, `…/indexes`, `/v1/vectorsdb/transactions` | same | 25 · 5000 · 5000 |
| Users and identities | `/v1/users`, `/v1/account/identities`, `/v1/users/identities`, `/v1/users/:id/memberships`, `/v1/users/:id/passkeys` | `account/users.rs`, `account/identities.rs`, `teams/memberships.rs`, `account/users/passkeys.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Account passkeys | `/v1/account/passkeys` | `account/passkeys.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Teams | `/v1/teams`, `/v1/teams/:team/memberships`, `/v1/account/memberships` | `teams.rs`, `teams/memberships.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Storage | `/v1/storage/buckets`, `/v1/storage/buckets/:bucket/files`, `/v1/tokens/buckets/:bucket/files/:file` | `storage/buckets.rs`, `storage/files.rs`, `storage/tokens.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Messaging | `/v1/messaging/topics`, `…/subscribers`, `/v1/messaging/messages`, `…/targets`, `/v1/messaging/providers`, `/v1/users/:id/targets` | `messaging/*`, `messaging/targets.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Compute | `/v1/functions`, `/v1/sites`, `…/deployments`, `…/variables`, `/v1/functions/:id/executions`, `/v1/sites/:id/logs` | `project/compute.rs`, `project/compute/variables.rs`, `project/function_executions.rs`, `project/site_logs.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Organization / project keys | `/v1/organization/projects`, `…/:project/keys`, `/v1/project/keys` | `project/directory.rs`, `project/keys.rs` → `catalog_page` | 25 (keys 5000) · 5000 · 5000 |
| Project config | `/v1/project/platforms`, `/v1/project/variables`, `/v1/proxy/rules` | `project/platforms.rs`, `project/compute/variables.rs`, `project/proxy.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Project videos | `/v1/project/videos/profiles` | `project/videos.rs` (custom parser) | **100** · unbounded · **uncapped** |
| Email templates / mocks / OAuth2 / policies | `/v1/project/templates/email`, `/v1/project/mock-phones`, `/v1/project/oauth2`, `/v1/project/policies` | `project/templates.rs`, `mocks.rs`, `oauth2.rs`, `policies.rs` (`pagination()`) | **25** templates/mocks, all OAuth2/policies · unbounded |
| Transactions | `/v1/databases/transactions`, `/v1/documentsdb/transactions`, `/v1/tablesdb/transactions`, `/v1/vectorsdb/transactions` | `transactions.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Presences | `/v1/presences` | `presences.rs` → `catalog_page` | 25 · 5000 · 5000 |
| Alerts / monitors | `/v1/alerts`, `/v1/monitors` | `alerts.rs` (custom SQL) | 25 · 5000 · 5000 |
| Notifications | `/v1/notifications` | `notifications.rs` (custom SQL) | 25 · 5000 · **uncapped** |
| Migrations | `/v1/migrations` | `migrations/jobs.rs` (custom SQL) | 25 · 5000 · **uncapped** |
| Reviews | `/v1/reviews`, `…/:review/events`, `/v1/reviews/learnings`, `…/repositories` | `reviews/query.rs` | 25 · 5000 · 5000 |
| Reports / insights | `/v1/reports`, `/v1/reports/:report/insights` | `reviews` query engine | 25 · 5000 · 5000 |
| Videos | `/v1/videos`, `…/renditions`, `…/captions` | `videos/query.rs` | 25 (children 1000) · 5000 · 5000 |
| Webhooks | `/v1/webhooks` | `webhooks/query.rs` (in-memory) | 25 · 5000 · 5000 |
| VCS | `/v1/vcs/installations`, `…/namespaces`, `…/providerRepositories`, `…/branches` | `vcs.rs` (custom parsers) | 25 · 5000 · **uncapped** |
| Usage | `/v1/usage/events`, `/v1/usage/gauges` | `usage.rs` (aggregate series) | 25 · 5000 · n/a |
| Schedules / transfers | `/v1/projects/:project/schedules`, `/v1/organization/transfers` | `project/directory/schedules.rs`, `transfers.rs` | 25 · **unbounded** · **uncapped** |

### 2.2 List routes without `queries` (21)

- `GET /v1/account/sessions`, `GET /v1/users/:userId/sessions` — no pagination in the reference either.
- `GET /v1/reviews/authors`, `GET /v1/reviews/categories` — reference aggregates all rows; no pagination.
- `GET /v1/console/scopes/project`, `…/scopes/organization`, `…/oauth2-providers` — static catalogues.
- `GET /v1/functions/templates`, `/v1/sites/templates` — `limit`/`offset`, default 25, max 5000.
- `GET /v1/functions/runtimes`, `…/specifications`, `/v1/sites/frameworks`, `…/specifications` — static arrays with `total`.
- Locale catalogues (`countries`, `countries/eu`, `countries/phones`, `continents`, `currencies`, `languages`) — static.
- S3 `ListBuckets` and `ListObjectsV2` — S3 marker/`max-keys` pagination, not the Appwrite `Query` contract.

### 2.3 GraphQL

GraphQL has no independent pagination. Its list resolvers forward `queries`, `search` and
`total` to the REST URL built in `graphql.rs:296-330`; all findings below therefore apply to
the corresponding GraphQL list field as well. `graphql/limits.rs:152-165` reads the first
`limit` query only for cost estimation.

## 3. Findings

Severity is impact against the reference contract, not exploitability. `P-xx` ids are used
by the risk list in §4.

### P-01 — Cursor documents (the PHP server SDK wire form) are rejected · **High**

**Endpoints:** every list route using `catalog_page`, `alerts`, `notifications`, `reviews`,
`videos`, `webhooks`, `vcs` (all 82 query-bearing routes except migrations).

**Observed:** the query parsers require `values` to be exactly one JSON **string**:

- `crates/fullboard/worker/src/database_queries.rs:652-655`
- `crates/fullboard/worker/src/notifications.rs:452-453`
- `crates/fullboard/worker/src/alerts.rs:2846-2849`
- `crates/fullboard/worker/src/videos/query.rs:415-418`
- `crates/fullboard/worker/src/reviews/query.rs:185-188`
- `crates/fullboard/worker/src/webhooks/query.rs:198-201`
- `crates/fullboard/worker/src/vcs.rs:781-784`, `vcs.rs:3480-3484`

`Query::cursorAfter(new Document(['$id' => $id]))` serialises to
`{"method":"cursorAfter","values":[{"$id":"…"}]}`. The Worker returns `400
general_query_invalid` for that payload. The reference `Cursor` validator explicitly
accepts a string **or a Document** (`Utopia\Database\Validator\Query\Cursor::isValid()`).
The repository's own reference e2e tests use the Document form, e.g.
`tests/e2e/Services/Organization/TransfersBase.php:264` and
`tests/e2e/Services/Functions/FunctionsCustomServerTest.php:534-546`.

**Impact:** PHP server SDK users and the ported reference e2e suite cannot paginate any of
these lists. Client SDKs that send a plain string work, which hides the gap in the Rust
scenario fixtures (they all use strings). `migrations/jobs.rs:464-466` already accepts both
forms, proving the intended shape.

**Fix:** accept `Value::String(id)` **or** `Value::Object(map)` whose `$id` is a string, in
one shared helper used by every engine. Reject arrays, empty IDs and objects without
`$id`. Keep `valid_id` length/charset checks.

---

### P-02 — Missing cursor returns 404 instead of the reference 400 · **High**

**Endpoints:** every `catalog_page` list (databases, documents, users, teams, storage,
messaging, compute, projects, keys, presences, transactions, …), plus `/v1/notifications`,
`/v1/migrations`, `/v1/webhooks`, `/v1/reviews*`.

**Observed:** `404 general_cursor_not_found`:

- `crates/fullboard/worker/src/catalog_page.rs:117-122`
- `crates/fullboard/worker/src/notifications.rs:146-151`
- `crates/fullboard/worker/src/migrations/jobs.rs:637-642`
- `crates/fullboard/worker/src/webhooks/query.rs:371-376`
- `crates/fullboard/worker/src/reviews/query.rs:400-405`

**Reference:** `general_cursor_not_found` is declared with **code 400** in
`app/config/errors.php:117-121` and every reference `XList` throws that exception.
`alerts`, `videos` and `vcs` already return 400 in this Worker, so the Worker is also
internally inconsistent.

**Impact:** status-code assertions, retry logic and SDK error mapping differ across half
the list surface. The reference e2e tests assert 400 (for example
`tests/e2e/Services/Functions/FunctionsCustomServerTest.php:566-571`).

**Fix:** return 400 in the five locations above; keep `general_cursor_not_found`.

---

### P-03 — Schedules and transfers drop filters, cursor and non-createdAt order · **High**

**Endpoints:** `GET /v1/projects/:projectId/schedules`,
`GET /v1/organization/transfers`.

**Observed:** both parsers only accept `limit`, `offset`, `orderAsc/orderDesc` on
`$createdAt`, `total`; every other query returns 400:

- `crates/fullboard/worker/src/project/directory/schedules.rs:274-315`
  (default `created_at DESC` at line 284; `_ => Err` at line 306)
- `crates/fullboard/worker/src/project/directory/transfers.rs:540-581`
  (default `created_at DESC` at line 550; `_ => Err` at line 572)

**Reference:** `Queries\Schedules` (`resourceType`, `resourceId`, `projectId`, `schedule`,
`active`, `region`) and `Queries\Transfers` (`recipientId`, `expire`) are full
`Utopia\Database\Query` lists with cursor support. The reference schedule e2e test filters
on `resourceType` and `active` and expects 200
(`tests/e2e/Services/Projects/Schedules/SchedulesConsoleClientTest.php:325-352`);
`TransfersBase.php:264` uses `cursorAfter` with a Document. Default order in the reference
is the collection's `$sequence` ascending, not `created_at DESC`.

**Impact:** two Console/API lists cannot be filtered or cursored; default first pages are
in a different order from the reference.

**Fix:** move both onto the shared `catalog_page`/`QueryPlan` path (or port the same
keyset gate), support the reference allowed attributes and default `$sequence ASC`, and
cap totals at 5000.

---

### P-04 — Video profile list loses search, cursor and its reference default limit · **High**

**Endpoint:** `GET /v1/project/videos/profiles`.

**Observed:** `project/videos.rs:396-428` accepts only `limit`, `offset`,
`orderAsc/orderDesc`; all other queries return 400 (line 427), and it has no top-level
`search` handling. Default limit is **100** (line 399). Total is an uncapped count
(lines 101-107).

**Reference:** `Project/Http/Project/Videos/Profiles/XList.php:81-120` allows
`Query::search('search', …)`, supports cursors, defaults to `APP_LIMIT_SUBQUERY` (**1000**)
when no limit is sent, orders by `height ASC` by default, and counts with
`APP_LIMIT_COUNT`. The reference e2e test sends
`Query::search('search', 'nomatch…')` and expects 200
(`tests/e2e/Services/Videos/VideosCustomServerTest.php:277-284`); the Worker returns 400.

**Impact:** the documented profile search is unavailable, the first page is 10× smaller,
cursor pagination is refused, and `total` can exceed 5000.

**Fix:** add `search` over the profile search index, cursor keyset, default limit 1000,
`LIMIT 5000` total cap; keep rejecting filters the reference profile validator does not
allow (`name`, etc.).

---

### P-05 — Totals are not capped at 5000 on seven list routes · **Medium**

**Endpoints and lines:**

| Endpoint | Count query |
|---|---|
| `/v1/projects/:project/schedules` | `project/directory/schedules.rs:54` |
| `/v1/organization/transfers` | `project/directory/transfers.rs:243` |
| `/v1/project/videos/profiles` | `project/videos.rs:103` |
| `/v1/notifications` | `notifications.rs:123` |
| `/v1/migrations` | `migrations/jobs.rs:696` |
| `/v1/vcs/installations` | `vcs.rs:869` |
| `/v1/vcs/…/providerRepositories` | `vcs.rs` provider total (see P-10) |

**Reference:** every list action calls `count(..., APP_LIMIT_COUNT)` with
`APP_LIMIT_COUNT = 5000` (`app/init/constants.php:32`). The Worker's `catalog_page`,
`alerts`, `reviews`, `videos` and `webhooks` already apply the cap, so this is a gap in
the custom engines, not a design decision.

**Impact:** `total` can exceed the reference value; the count scans the whole table;
clients that render "N results" or compute page counts disagree.

**Fix:** wrap each count in `SELECT count(*) FROM (SELECT 1 … LIMIT 5000)`.

---

### P-06 — Sequence defaults use `rowid`, not the imported `$sequence` · **Medium**

**Endpoints:** storage buckets, storage files, file tokens, project keys, transactions.

**Observed:** the list sources project the rowid as `sequence`:

- `crates/fullboard/worker/src/storage/buckets.rs:62`
- `crates/fullboard/worker/src/storage/files.rs:36`
- `crates/fullboard/worker/src/storage/tokens.rs:100`
- `crates/fullboard/worker/src/project/keys.rs:123`
- `crates/fullboard/worker/src/transactions.rs:159`

`$sequence` filters/orders (`database_queries.rs:117-127`) therefore compare the local
rowid. The storage importer preserves the source sequence in
`source_sequence` (`crates/fullboard/migration/src/storage.rs:118-138,208-212`), so the
two numbers can diverge after an upsert, a re-import, or an out-of-order fixture.

**Impact:** default order and `orderAsc('$sequence')`/`Query::equal('$sequence', …)` do not
match the reference after import; a cursor issued from a reference instance can select the
wrong boundary.

**Fix:** use `coalesce(source_sequence, rowid)` for tables that store it, or add the
column and backfill it for keys/transactions/tokens. Keep the rowid only as a last-resort
fallback.

---

### P-07 — Bucket list has no permission filter and counts hidden buckets · **Medium**

**Endpoint:** `GET /v1/storage/buckets`.

**Observed:** the source is `SELECT … FROM platform_storage_buckets WHERE project_id = ?1`
with no collection-permission or actor-role predicate
(`crates/fullboard/worker/src/storage/buckets.rs:62-65`). Page and total include every
bucket in the project.

**Reference:** `Storage/Http/Buckets/XList.php:91-100` calls
`$dbForProject->find('buckets', $queries)` after `dbForProject` authorization, so only
readable buckets are returned and counted.

**Impact:** a caller with `buckets.read` sees bucket names/totals that the reference would
hide. In the default role table only admins hold `buckets.read`, so this is a
defence-in-depth gap rather than an anonymous leak; custom roles or future scope changes
widen it. The total is also wrong for any filtered caller.

**Fix:** reuse the `policy`/`granted` predicate already used by file list, or filter the
source by the actor's read permissions before the page cut.

---

### P-08 — Tie-breaker column and direction differ from the reference · **Medium**

**Endpoints:** every list with a cursor and a non-unique `orderAsc/orderDesc`.

**Observed:** the Worker appends `cursor_key` (the `$id`) instead of `$sequence`, and
chooses the direction from the first or last order:

- `crates/fullboard/worker/src/database_queries.rs:837-857`
- `crates/fullboard/worker/src/alerts.rs:2964-2973`
- `crates/fullboard/worker/src/reviews/query.rs:214-216`
- `crates/fullboard/worker/src/videos/query.rs:254-258`
- `crates/fullboard/worker/src/migrations/jobs.rs:607-612`
- `crates/fullboard/worker/src/notifications.rs:404-407` (always `$id ASC`)
- `crates/fullboard/worker/src/webhooks/query.rs:341-345`

**Reference:** `Documents::addTieBreaks()` appends `$sequence`, using the leading order
direction only when the leading attribute is `$createdAt`/`$updatedAt` (otherwise ASC).
`Execution\Store` appends `$sequence` and then `$id` for logs/executions.

**Impact:** with duplicate values in the sorted attribute (two users with the same name,
two deployments with the same status), the page boundary and therefore the page contents
differ from the reference. A cursor captured from the reference instance does not address
the same row on the Worker and can skip or repeat rows. `notifications` is the worst case:
`orderDesc('$createdAt')` still appends `$id ASC`.

**Fix:** use `$sequence` as the secondary key with the reference direction; keep `$id` only
after `$sequence` (it is harmless because `$sequence` is unique) and use the same direction
for `$id`.

---

### P-09 — `search` is unsupported on databases, collections, buckets and files · **Medium**

**Endpoints:** `GET /v1/databases`, `…/collections`, `/v1/storage/buckets`,
`/v1/storage/buckets/:bucket/files`; also `GET /v1/users/identities`.

**Observed:** the top-level `search` parameter is only accepted for
Users, Projects, Teams, Memberships, Messages, Providers, Topics, Subscribers, ProxyRules
and ComputeResources; all other catalogs return `501 general_query_unsupported`
(`crates/fullboard/worker/src/database_queries.rs:587-605`). `Catalog::Identities` is
explicitly rejected at lines 588-590. A `queries[]` `search` method follows the same
whitelist in `compile()` (`database_queries.rs:1160-1185`).

**Reference:** these list actions declare a `search` parameter and add
`Query::search('search', $search)`:
`Databases/Http/DocumentsDB/XList.php:47`, `…/Collections/XList.php:55`,
`Storage/Http/Buckets/XList.php:54`, `…/Files/XList.php:62`, and
`Users/Http/Users/Identities/XList.php:53`. Account identities does not expose search, but
the users route does.

**Impact:** documented list search returns 501 instead of filtered results. Console search
boxes and SDK calls that pass `search` fail.

**Fix:** add the relevant FTS tables/predicates (`platform_*_search`) for databases,
collections, buckets, files and identities, or return the reference `400`/filtered result
rather than 501.

---

### P-10 — GitLab provider-repository list filters after the provider page cut · **Medium**

**Endpoint:** `GET /v1/vcs/gitlab/installations/:id/providerRepositories`
(and the generic provider-repository route when the provider is GitLab).

**Observed:** the list requests one provider page with `per_page = limit`, then drops every
project whose `namespace.path` is not the requested owner:

- `crates/fullboard/worker/src/vcs.rs:2620-2648`
  (`per_page` at 2626, filter at 2637-2644, `total = repos.len()` at 2647).

**Impact:** a page can return fewer than `limit` rows even when matching repositories
exist; `total` is only the filtered size of that one provider page, not the number of
matching repositories. This is the "filter after the page cut" class of bug.

**Fix:** use the group endpoint (the 404 fallback path) so the provider filters by owner
before paging, or scan provider pages and filter before slicing/counting, as the Gitea and
GitHub search paths already do.

---

### P-11 — VCS installations: wrong default order, select ignored, total uncapped · **Medium**

**Endpoint:** `GET /v1/vcs/installations`.

**Observed:** default order is `created_at ASC` (`crates/fullboard/worker/src/vcs.rs:736`);
`select` is silently ignored (`vcs.rs:800`); total is uncapped
(`vcs.rs:866-874`). The cursor comparison is `order … OR (order = … AND id …)`
(`vcs.rs:860-866`).

**Reference:** `Installations/XList.php` uses `find()` with no default order (`$sequence
ASC`), rejects `select` (the validator does not allow it), and counts with
`APP_LIMIT_COUNT`. `$id`/`$sequence` ordering is accepted by the reference validator but
rejected by the Worker's attribute match (`vcs.rs:770-778`).

**Impact:** first-page order differs after import; a client passing `select` gets full
objects instead of an error; total can exceed 5000; ordering by `$id`/`$sequence` returns
400.

**Fix:** default to `sequence ASC`, accept the internal attributes, reject `select` with
400, and cap the count.

---

### P-12 — Email templates and mock numbers default to 25 while the reference returns all · **Low**

**Endpoints:** `GET /v1/project/templates/email`, `GET /v1/project/mock-phones`.

**Observed:** `pagination(request, 25)`:

- `crates/fullboard/worker/src/project/templates.rs:152-153`
- `crates/fullboard/worker/src/project/mocks.rs:83-84`

**Reference:** both actions parse only `limit`/`offset` and call
`array_slice($items, $offset, $grouped->limit ?? null)`, so no limit means **all** items
(`Project/Http/Project/Templates/Email/XList.php:105-107`,
`Project/Http/Project/MockPhone/XList.php:73-78`). The total is computed before slicing,
so the Worker returns `total > count(templates)` with no way to fetch the remainder except
by guessing a limit.

**Impact:** projects with more than 25 stored email templates or mock numbers see a
truncated list by default. Policies and OAuth2 use the full length already, so this is an
inconsistency inside the same helper.

**Fix:** pass the collection length as the default, as `project/policies.rs:186` and
`project/oauth2.rs:147` already do; or make `pagination()` default to "all" when the
caller has no cap.

---

### P-13 — Reviews cursor lookup requires the cursor to match the current filters · **Low**

**Endpoint:** every `/v1/reviews*` list using `reviews/query.rs`.

**Observed:** the cursor sort row is selected with the **same `where_clause`** as the page:

`crates/fullboard/worker/src/reviews/query.rs:391-399`:
`SELECT json_array(…) FROM view WHERE {where_clause} AND cursor_key = ?`

**Reference:** the service fetches the cursor document independently
(`getDocument('reviews', $cursorId)`), then sets it as the order anchor; the cursor does
not have to satisfy the new filters.

**Impact:** a cursor from an unfiltered list used with a filter returns 404 even though the
cursor exists; the 404 also has the wrong status (P-02).

**Fix:** look up the cursor with only the tenant/repository scope, not the caller's
predicates.

---

### P-14 — Webhooks list loads every row into memory and filters in Rust · **Medium**

**Endpoint:** `GET /v1/webhooks`.

**Observed:** `crates/fullboard/worker/src/webhooks.rs:596-604` selects all webhooks of the
project (`ORDER BY sequence`) with no SQL `LIMIT`; `webhooks/query.rs:348-383` filters,
sorts, applies the cursor and slices in Rust. `total` is `filtered.len().min(5000)`
(line 366). The cursor is searched in the already-filtered list (lines 368-377), so it is
not found when the cursor row does not match the filter.

**Impact:** a project with many webhooks (or a few large `$permissions`/events arrays) can
exceed the Worker CPU/memory budget before the page is cut. Filtering/cursor semantics
also differ from the reference when the cursor is outside the filter. The 404 status is
P-02.

**Fix:** move filters/order/cursor into SQL (the `platform_webhooks` table already has a
`(project_id, sequence)` index), or at minimum page the SQL read before loading rows.

---

### P-15 — `cursor` + `offset` is rejected by notifications and webhooks · **Low**

**Endpoints:** `/v1/notifications`, `/v1/webhooks`.

**Observed:** explicit 400:

- `crates/fullboard/worker/src/notifications.rs:409-411`
- `crates/fullboard/worker/src/webhooks/query.rs:162-164`

**Reference:** `Database::find()` passes both to the adapter; offset is applied to the
cursor-filtered read. The reference does not reject the combination. The shared
`catalog_page` path also allows it, so the Worker is internally inconsistent.

**Impact:** a client that carries both parameters gets 400 only on these two services.

**Fix:** remove the rejection and apply offset after the cursor gate.

---

### P-16 — Pagination error envelope differs for `total` and invalid cursor/order · **Medium**

**Endpoints:** all `catalog_page` lists; the custom engines return their own variants.

**Observed:**

- Invalid `total` returns `400 general_query_invalid` "Invalid query"
  (`database_queries.rs:580-585`), while the reference `Boolean` action parameter rejects
  it as `400 general_argument_invalid` with the parameter description.
- An invalid cursor value/format or an unknown order attribute returns `400
  general_query_invalid` "Invalid query" with no detail (`catalog_page.rs:196-203`),
  while the reference appends the validator description (`Invalid cursor: …`,
  `Invalid query: …`).
- A null order value returns `400 database_query_order_null` without naming the attribute
  (`catalog_page.rs:125-130`), while reference and the Worker's `alerts`/`videos` engines
  name it.

**Impact:** SDK/e2e assertions on error `type` or message fail; operators cannot tell
which attribute was rejected.

**Fix:** use `general_argument_invalid` for the `total` parameter; carry the validator
message through `QueryError`; name the null order attribute.

---

### P-17 — `limit > 5000` returns 501 “not ported” and the cap is stricter than the reference validator · **Low**

**Endpoints:** all `catalog_page` lists.

**Observed:** `crates/fullboard/worker/src/database_queries.rs:617-621` returns
`QueryError::Unsupported` for `limit > 5000`; `catalog_page.rs:199-201` maps that to
**501 general_query_unsupported** ("This catalog query method has not been ported to D1").

**Reference:** `Query\Limit` has no default 5000 cap (its constructor default is
`PHP_INT_MAX`); only the total is capped by `APP_LIMIT_COUNT`. If a 5000 cap is an
intentional product rule, the reference rejects it as a **400** invalid query, not 501.

**Impact:** a limit above 5000 is reported as an unimplemented feature rather than an
invalid parameter; clients may retry or treat the endpoint as unported. The error is also
inconsistent with the schedules/transfers parsers, which accept unbounded limits.

**Fix:** decide the cap. If 5000 is intended, return 400 with a range message; if the
reference behaviour is intended, remove the cap. Never return 501 for a value error.

---

### P-18 — Ordered attributes are not index-backed · **Medium**

**Endpoints:** all `catalog_page` lists that order on an attribute projected from JSON.

**Observed:** many orderable attributes compile to `json_extract(response, …)` with no
matching D1 index, for example:

- Users `name` (`database_queries.rs:164`); the only expression index on users is the
  phone index (`migrations/0020_users_catalog.sql:6`). The reference has `_key_name`.
- Compute `name`/`enabled` (`database_queries.rs:200-201`) although `enabled` is a real
  column added in `0039_static_site_assets.sql`; no index covers either.
- Compute deployments `status`/`type` (`database_queries.rs:225-231`) and
  `$createdAt` (`database_queries.rs:122`); the branch-deployment index is the only
  composite index in `0038_compute_deployment_catalog.sql`.
- Files `mimeType`/`folder`/`key` (`database_queries.rs:135-139`); no file index covers them.
- Messages `status`/`description` (`database_queries.rs:140-146`); only the scheduled-due
  index exists.

**Impact:** D1 scans and sorts the project's rows for these orders. At the 5000-row count
cap or with a deep offset this can hit Worker CPU limits and turn a paginated list into a
timeout. The reference serves the same order from collection indexes.

**Fix:** add stored/generated columns and `(project_id, value, id)` indexes for the
frequently ordered attributes, or restrict orderable attributes to indexed columns with a
clear 400 for the rest.

---

### P-19 — `select` is over-accepted on videos/migrations and drops system attributes · **Low**

**Endpoints:** `/v1/videos`, `…/renditions`, `…/captions`, `/v1/migrations`.

**Observed:** the videos parser accepts `select` (`videos/query.rs:428-448`) and the
projection keeps only the selected keys (`videos/query.rs:369-371`), removing `$id`,
`$createdAt`, `$updatedAt` and `$permissions`. Migrations select keeps `$id`,
`$createdAt`, `$updatedAt` but not the other `$` keys (`migrations/jobs.rs:708-717`).

**Reference:** `Videos`/`VideoRenditions`/`VideoCaptions`/`Migrations` validators extend
`Base` without `isSelectQueryAllowed()`, so `select` is rejected as an invalid query.
When a select is allowed (documents, projects, deployments), the reference always
preserves every internal `$…` attribute (`applySelectFiltersToDocuments()`).

**Impact:** a caller who sends `select` gets 200 with models missing required system
fields instead of the reference 400; SDK response validation can fail.

**Fix:** reject `select` on these catalogs, or if it is intentionally supported, retain
all `$` attributes and validate the selected names against the model.

---

### P-20 — Attributes/indexes `$sequence` ordering returns 501 · **Low**

**Endpoint:** `GET /v1/databases/:db/collections/:collection/attributes`,
`…/indexes` and the TablesDB/DocumentsDB variants.

**Observed:** `database_queries.rs:118` returns `QueryError::Unsupported` for
`(Attributes, "$id" | "$sequence")` and `(Indexes, "$sequence")`; line 265 does the same
for the indexes `attributes` filter. `catalog_page.rs:199-201` maps that to 501.

**Reference:** `Queries\Attributes` and `Queries\Indexes` inherit the internal `$id`,
`$createdAt`, `$updatedAt`, `$sequence` attributes, so ordering by `$sequence` is valid
and maps to the schema `position` order.

**Impact:** a valid reference order returns 501; clients cannot request the natural
schema order explicitly.

**Fix:** map `$sequence` to `position`/`cursor_key` ordering for attributes and indexes
instead of returning unsupported.

---

### P-21 — Usage multi-metric paging applies offset across the flattened series · **Low / needs parity check**

**Endpoints:** `GET /v1/usage/events`, `GET /v1/usage/gauges`.

**Observed:** `crates/fullboard/worker/src/usage.rs:694-718` fetches up to
`limit + offset` points **per metric**, flattens all metrics into one vector, sorts it and
applies one `skip(offset).take(limit)` across the combined vector. A page with 10 metrics
therefore divides the page between metrics and shifts later metrics out of view.

**Reference:** Events sends one `Query::limit`/`Query::offset` to the usage store and
groups the returned rows; Gauges pages each metric with `array_slice($folded, $offset,
$limit)` (`Usage/Http/Gauges/XList.php:305`). The exact multi-metric offset semantics
should be compared against the usage store before changing either side; only the
flat-vs-per-metric mismatch is confirmed here.

**Impact:** multi-metric usage exports can omit points that the reference returns,
especially when one metric has many groups.

**Fix:** define pagination per metric (the Gauge reference) or per row across metrics and
apply the same rule in both implementations.

---

## 4. Top 20 risks

Ranked by conformance damage × affected surface.

1. **P-01** Cursor Document rejection — every list route except migrations; PHP server SDK
   and reference e2e tests cannot paginate.
2. **P-02** Cursor-not-found 404 — every catalog list plus notifications, migrations,
   webhooks, reviews.
3. **P-03** Schedules/transfers have no filters, cursor or correct default order.
4. **P-04** Video profile search/cursor/default-limit gap.
5. **P-05** Uncapped totals on seven routes.
6. **P-06** `sequence = rowid` on storage, keys and transactions.
7. **P-07** Bucket list is not permission-filtered.
8. **P-08** Tie-breaker is `$id` instead of `$sequence`, with inconsistent direction.
9. **P-09** Search 501 on databases, collections, buckets, files and users identities.
10. **P-10** GitLab provider-repository filter after the page cut.
11. **P-11** VCS installations wrong default order, ignored select, uncapped total.
12. **P-14** Webhooks loads and sorts every row in memory.
13. **P-16** Invalid `total`/cursor/order error type and message drift.
14. **P-13** Reviews cursor must match the current filters.
15. **P-12** Email templates and mock numbers silently truncate at 25.
16. **P-15** Notifications/webhooks reject cursor + offset.
17. **P-17** Limit > 5000 is reported as 501 instead of a value error.
18. **P-18** Ordered JSON attributes are not index-backed.
19. **P-19** Select over-accepted on videos/migrations, system fields dropped.
20. **P-20** Attributes/indexes `$sequence` ordering returns 501.

P-21 (usage multi-metric paging) is the first item to verify with a parity fixture before
it is promoted into the list.

## 5. No issue found

The following areas were checked and match the reference in the audited snapshot:

- **Default limit 25** on all `catalog_page` lists, the alerts/notifications/migrations/
  reviews/videos/webhooks/VCS query engines, and the compute templates endpoint.
- **First `limit`/`offset`/`cursor` wins** when a query list repeats them, matching
  `Query::groupByType()`.
- **`total=false` returns 0** without executing the count on catalog, alerts, reviews,
  videos, webhooks, schedules, transfers, profiles and notifications.
- **Counts ignore limit, offset and cursor**; they count filters only, matching
  `Database::count()`. The catalog count is a separate `SELECT count(*) … LIMIT 5000`
  (`catalog_page.rs:93-102`) and is not affected by the cursor gate added later.
- **Filters run before the page cut** in every SQL list engine: records/documents ACL and
  collection joins (`records.rs:81-103`), file bucket/state ACL (`storage/files.rs:33-45`),
  message-target membership (`messaging/messages.rs:194-213`), presence expiry/ACL
  (`presences.rs:64-75`), project visibility (`project/directory.rs:282-287`) and
  compute resource grants (`project/compute.rs:302-314`).
- **Total is counted after filters and before pagination** everywhere.
- **Cross-tenant cursor lookup** is scoped by project (and by database/collection, team,
  user or repository where applicable) in catalog, alerts, notifications, migrations,
  reviews, videos, webhooks and VCS.
- **`cursorBefore`** reverses the SQL direction and reverses the returned page back, in
  catalog, alerts, notifications, migrations, reviews and videos.
- **Null order values** during a cursor read return `database_query_order_null` (the
  message gap is P-16; the status and code are right).
- **`queries` limits**: at most 100 queries and 4096 bytes per query are enforced
  (`database_queries.rs:610-614`, and the custom engines).
- **Records `select`** preserves every internal `$…` field through `STORED_FIELDS`
  (`database_queries.rs:1063-1075`); relation expansion is applied after pagination but
  never removes rows.
- **Compute logs/executions** default to `$sequence DESC` and append a stable secondary
  key, matching `Appwrite\Execution\Store::compileQueries()`.
- **Alerts, reviews, videos and webhooks** cap totals at 5000 (`alerts.rs:3047`,
  `reviews/query.rs:381`, `videos/query.rs:269`, `webhooks/query.rs:366`).
- **Schedules and transfers** use a stable `(created_at, rowid)` order within their
  reduced feature set.
- **Sessions, review authors/categories, console catalogues and locale catalogues** are
  unpaginated in the reference too; the Worker matches that shape.
- **GraphQL list fields** do not add a second pagination implementation; they forward to
  the REST list paths and inherit the findings above unchanged.
- **S3 `ListObjectsV2`** uses S3 marker/`max-keys` semantics rather than `Query` and was
  not judged against this contract.

## 6. Suggested fix order

1. Central cursor decoder that accepts string **and** `{ "$id": … }` (P-01), used by
   `database_queries`, alerts, notifications, reviews, videos, webhooks and VCS.
2. Correct the five 404 cursor sites to 400 (P-02).
3. Move schedules/transfers and video profiles onto the shared query/cursor path
   (P-03, P-04), then add the 5000 total cap to the seven uncovered counts (P-05).
4. Align the tie-breaker to `$sequence` (P-08) and fix the rowid/`source_sequence`
   projections (P-06).
5. Add the missing search indexes/predicates (P-09), bucket ACL filtering (P-07), and the
   GitLab pre-pagination filter (P-10).
6. Close the smaller error/shape gaps (P-11 … P-20) and verify usage multi-metric paging
   (P-21) with a fixture.