# HTTP API map: PHP reference → Rust Worker

Read-only map of the reference HTTP actions under
`src/Appwrite/Platform/Modules/**` to the Rust modules and route tables under
`crates/fullboard/worker/src`. It is a static inventory, not a parity result.

- **Reference:** `src/Appwrite/Platform/Modules/**` at the migration witness commit
  `f5ceb0b92ad128b13f81110b85f63d044d426654` (the commit `fullboard-migration` reads).
- **Candidate:** the working tree at the 2026-11-24T22:00Z snapshot, including the
  in-flight migration changes. The build was not used as evidence; an earlier
  `worker-build` run failed on unrelated in-flight edits, so **no route was exercised**
  here. New files that are present but not declared in a route table are still counted as
  missing.
- **In scope:** HTTP action declarations (`setHttpPath`, `httpAlias`, and the `Http::*`
  registrations in `Console/Http/Redirects`). Workers, CLI tasks, realtime and MQTT
  protocols, and the GraphQL schema internals are out of scope.
- **Handler paths** below are relative to `crates/fullboard/`; **scenario/proof paths**
  are relative to `crates/fullboard/migration/`.

## How to use this map

### Find an endpoint

1. Search this file for the method + path (`GET /v1/teams/:teamId`) or for the service
   (`Teams`, `Databases`, `Project`). Path parameters keep the reference spelling
   (`:teamId`, `:databaseId`).
2. Use the row's *Reference action files* column to open the PHP action. It is relative
   to `src/Appwrite/Platform/Modules/<Service>/` unless it starts with another service
   directory (for example `Databases/...` inside the `Databases` module).
3. Verify the row against the source: `setHttpPath`/`httpAlias`, `label('scope', …)` and
   `label('sdk', …)` are in the action constructor.

### Find its handler

1. Start at `crates/fullboard/worker/src/lib.rs` (`fetch` → `dispatch` →
   `dispatch_rest`). The `dispatch_rest` order is significant: an earlier module can
   claim a path before a later one sees it. The main order is: service modules
   (`embeddings`, `avatars`, `alerts`, `s3`, `vcs`, `migrations`, `notifications`,
   `reviews`, `usage`, `videos`), `console`, mock OAuth2/OIDC, project directory,
   project, messaging, presences, teams, account, catalog/schema writes, storage,
   transactions, records, collections/databases/locale/health, mock, webhooks, then
   `http::route_not_found()`.
2. In the owning module, read its `Route::lookup` / `matches` / `matches_route` table.
   Rows in this document name the module file; the exact arm is the match on the same
   method and path shape.
3. A route only exists if an arm returns a route **and** a `respond` handler is
   reachable from it. A `matches` gate without a `lookup` arm still ends in 404; this
   document marks that as missing.

### Add a route

1. Add the arm to the owning module's `lookup`/`matches` table (and a new dispatch
   entry in `lib.rs` only when the route introduces a new module). Reuse the existing
   `Access::Scope` names from `worker/src/access.rs`; add a new scope in
   `worker/src/project/keys/scopes.rs` only when the reference introduces one.
2. Add the contract to the migration scenario set: create or extend a manifest under
   `crates/fullboard/migration/scenarios/` with a `contract_id` shaped like
   `http:<reference source path>:<line>:<METHOD>`. Register the manifest in
   `crates/fullboard/migration/src/parity_http.rs` (`append_scenario_ids`) when it is
   part of the parity registry; a manifest that is not registered is candidate-only.
3. Add a proof only when the behavior cannot be driven over HTTP. Proof files live in
   `crates/fullboard/migration/fixtures/*proof*` and are evidence, not parity scenarios.
4. Run `target/debug/fullboard-migration contracts`, then the matching `parity-http`
   manifest, then update this file and any coverage report whose counts move.

### How the registry relates to this document

`fullboard-migration contracts` reads the pinned reference commit and emits one contract
per HTTP declaration, plus non-HTTP contracts (workers, commands, config). The current
registry has **1,510 contracts**, of which **850 are HTTP contracts under
`Modules/**`**. Each contract id looks like
`http:src/Appwrite/Platform/Modules/Teams/Http/Teams/Create.php:43:POST` and carries one
state: `implemented_unverified`, `partially_implemented`, `requires_review`,
`discovered`, `requires_resolution`, or `blocked`.

The two views answer different questions:

| Question | Use |
|---|---|
| Is this exact method/path dispatched, and by which Rust file? | this document |
| What is the machine state of this reference declaration, and which test IDs cite it? | `fullboard-migration contracts` + `files`/`parity-*` |
| Why does a contract have no owner? | `src/main.rs` `port_target()` / `port_state()` |

The registry is **coarser than this map**: its state follows the reference action file
(`port_target`), not each alias or method arm. A `discovered` contract can still have a
working handler (many Project policy routes are `discovered` but handled by
`worker/src/project/policies.rs`), and a `partially_implemented` file can contain a
route that no `lookup` arm accepts. Use the registry for contract/test-ID bookkeeping;
use this document to see the route table and the missing arms.

## Reading the tables

Each service table groups declarations that share one path shape; the number in
parentheses is the number of reference declarations in that row. The *Reference action
files* cell lists the action files (or the `{Create,Update}`/`*` pattern that expands to
them). A row is `implemented` only when an arm in the named Rust module accepts that
shape; service-level `partial` does not mean every route is missing, it means at least
one route or documented behavior gap remains.

## Service summary

**Implemented** = every reference route has a dispatcher arm and a handler reachable from
it, and this audit found no route-level gap. **Partial** = at least one route is missing,
or a documented behavior gap applies to the service. **Missing** = no route is handled.
**Out of scope** = console frontend or Cloud control-plane surface with no reference route
in `Modules/**`. See [Out of scope](#out-of-scope).

| Service | Routes | Missing | Status | Last-known scenario / proof |
|---|---:|---:|---|---|
| Account | 79 | 0 | partial | `fixtures/account-flow-proof.mjs`; `scenarios/account-mfa.json`, `scenarios/passkeys.json` |
| Advisor | 5 | 0 | partial | `fixtures/reviews-proof.mjs` (reports/insights section) |
| Alerts | 8 | 0 | implemented | `fixtures/alerts-proof.mjs` |
| Avatars | 17 | 3 | partial | `fixtures/mock-routes-proof.mjs` (malformed fixtures only) |
| Console | 8 (+7 redirects) | 0 | partial | `fixtures/console-admin-proof.mjs`; `scenarios/console-bootstrap.json` |
| Databases | 207 | 6 | partial | `fixtures/database-families-proof.sql`; `scenarios/database-families.json` |
| Functions | 34 | 0 | partial | `fixtures/compute-execution-proof.mjs`; `scenarios/function-sync.json` |
| GraphQL | 3 | 0 | partial | `fixtures/graphql-proof.md`; `scenarios/graphql.json` |
| Health | 15 | 0 | partial | `fixtures/health-proof.mjs` |
| Locale | 8 | 0 | implemented | `fixtures/config-coverage-proof.mjs` (catalog; no route proof) |
| Messaging | 52 | 0 | partial | `fixtures/messaging-proof.sql`, `fixtures/messaging-dispatch-proof.mjs` |
| Migrations | 17 | 0 | partial | `fixtures/migrations-api-proof.mjs` |
| Mock | 19 | 0 | implemented | `fixtures/mock-routes-proof.mjs` |
| Notifications | 3 | 0 | implemented | `fixtures/notifications-usage-proof.mjs` |
| Organization | 16 | 0 | partial | `fixtures/catalog-projects-proof.sql`; `scenarios/organization-keys.json` |
| Presences | 5 | 0 | partial | `fixtures/presences-mqtt-proof.mjs`; `scenarios/presences.json` |
| Project | 132 | 0 | partial | `fixtures/project-oauth2-proof.sql`; `scenarios/project-policies.json` |
| Projects | 13 | 0 | partial | `fixtures/catalog-projects-proof.sql`; `scenarios/catalog-projects.json` |
| Proxy | 12 | 0 | implemented | `scenarios/proxy-rules.json`; `fixtures/proxy-rules.jsonl` |
| Reviews | 23 | 0 | partial | `fixtures/reviews-proof.mjs` |
| S3 | 4 | 0 | partial | `fixtures/s3-gateway-proof.mjs` |
| Sites | 27 | 0 | partial | `fixtures/static-sites-proof.mjs`; `scenarios/site-static.json` |
| Storage | 14 | 0 | partial | `fixtures/storage-acl-proof.mjs`, `fixtures/storage-encryption-proof.mjs` |
| Teams | 13 | 0 | partial | `fixtures/teams-lifecycle-proof.mjs`; `scenarios/teams.json` |
| Tokens | 5 | 0 | partial | `fixtures/access-proof.mjs` (token scopes); no route proof |
| Usage | 2 | 0 | partial | `fixtures/notifications-usage-proof.mjs` |
| Users | 47 | 0 | partial | `fixtures/access-proof.mjs`; `scenarios/users.json` |
| VCS | 26 | 0 | partial | `fixtures/vcs-proof.mjs` |
| Videos | 25 | 0 | implemented | `fixtures/videos-api-proof.mjs` |
| Webhooks | 12 | 6 | partial | `fixtures/webhooks-proof.mjs` |

## Account

79 declarations. All path shapes have a handler. The service remains **partial**: email
and SMS delivery, MQTT effects, device admin mode and several OAuth2 provider
capabilities are recorded as incomplete in `rfc/migration-rust-cloudflare.md`; none of
that removes a route.

| Method / path | Reference action files (`Http/...`) | Scope | Rust handler | Status |
|---|---|---|---|---|
| `POST /v1/account` | `Account/Create.php` | `sessions.write` | `worker/src/account/authenticate.rs` | implemented |
| `GET /v1/account` | `Account/Get.php` | `account` | `worker/src/account.rs` | implemented |
| `DELETE /v1/account` | `Account/Delete.php` | `account` | `worker/src/account/lifecycle.rs` | implemented |
| `PATCH /v1/account/name`, `/email`, `/phone`, `/password`, `/status` (5) | `Account/{Name,Email,Phone,Password,Status}/Update.php` | `account` | `worker/src/account/{contact,password_change,lifecycle}.rs` | implemented |
| `GET`, `PATCH /v1/account/prefs` (2) | `Account/Prefs/{Get,Update}.php` | `account` | `worker/src/account.rs` | implemented |
| `POST /v1/account/devices`; `GET`, `DELETE /v1/account/devices/:deviceId`; `PATCH /v1/account/devices/:deviceId/session` (4) | `Account/Devices/{Create,Get,Delete,Sessions/Update}.php` | `sessions.write` | `worker/src/account/devices.rs` | implemented |
| `GET /v1/account/identities`; `DELETE /v1/account/identities/:identityId` (2) | `Account/Identities/{XList,Delete}.php` | `account` | `worker/src/account/identities.rs` | implemented |
| `POST /v1/account/jwts`; `POST /v1/account/jwt` (2) | `Account/JWTs/Create.php` | `account` | `worker/src/account/jwts.rs` | implemented |
| `GET /v1/account/memberships` | `Account/Memberships/XList.php` | `account` | `worker/src/teams/memberships.rs` | implemented |
| `PATCH /v1/account/mfa`; `GET /mfa/factors`; `POST`, `PUT /mfa/challenge(s)`; `POST`, `PUT`, `DELETE /mfa/authenticators/:type`; `GET`, `POST`, `PATCH /mfa/recovery-codes` (12) | `Account/MFA/{Update,Factors/XList,Challenges/Create,Challenges/Update,Authenticators/Create,Authenticators/Update,Authenticators/Delete,RecoveryCodes/Get,RecoveryCodes/Create,RecoveryCodes/Update}.php` | `account` | `worker/src/account/mfa.rs`, `mfa/{factors,challenges}.rs` | implemented |
| `GET`, `POST /v1/account/passkeys`; `GET`, `PATCH`, `DELETE /v1/account/passkeys/:passkeyId`; `PUT /v1/account/passkeys/:passkeyId/verification` (6) | `Account/Passkeys/{XList,Create,Get,Update,Delete,Verification/Update}.php` | `account` | `worker/src/account/passkeys.rs` | implemented |
| `POST`, `PUT /v1/account/recovery`; `POST`, `PUT /v1/account/recovery/otp`; `POST`, `PUT /v1/account/verifications/email`; `POST`, `PUT /v1/account/verification`; `POST`, `PUT /v1/account/verifications/email/otp` (10) | `Account/Recovery/{Create,Update,OTP/Create,OTP/Update}.php`, `Account/Verifications/Email/{Create,Update,OTP/Create,OTP/Update}.php` | `sessions.write`, `account`, `public` | `worker/src/account/email_tokens.rs` | implemented |
| `POST`, `PUT /v1/account/verifications/phone`; `POST`, `PUT /v1/account/verification/phone` (4) | `Account/Verifications/Phone/{Create,Update}.php` | `account`, `public` | `worker/src/account/phone.rs` | implemented |
| `GET`, `DELETE /v1/account/sessions`; `POST /v1/account/sessions`; `GET`, `PATCH`, `DELETE /v1/account/sessions/:sessionId` (6) | `Account/Sessions/{XList,Bulk/Delete,Email/Create,Get,Update,Delete}.php` | `account`, `sessions.write` | `worker/src/account/sessions.rs` | implemented |
| `POST /v1/account/sessions/anonymous`, `/email`, `/magic-url`, `/phone`, `/token`; `PUT /v1/account/sessions/magic-url`, `/phone` (7) | `Account/Sessions/{Anonymous/Create,Email/Create,MagicURL/Update,Phone/Update,Token/Create}.php`, `Account/Tokens/{MagicURL,Phone}/Create.php` | `sessions.write` | `worker/src/account/authenticate/login_tokens.rs`, `phone.rs` | implemented |
| `GET /v1/account/sessions/oauth2/:provider`; `GET .../:provider/redirect`; `GET`, `POST /v1/account/sessions/oauth2/callback/:provider/:projectId` (4) | `Account/Sessions/OAuth2/{Get,Redirect/Get,Callback/Get,Callback/Create}.php` | `sessions.write`, `public` | `worker/src/account/oauth2.rs`, `oauth2/start.rs`, `oauth2/complete.rs` | implemented |
| `POST /v1/account/sessions/ldap`; `POST /v1/account/sessions/id-token` (2) | `Account/Sessions/LDAP/Create.php`, `Account/Sessions/IdToken/Create.php` | `sessions.write` | `worker/src/account/ldap.rs`, `account/authenticate/native_oidc.rs` | implemented |
| `POST /v1/account/targets/push`; `PUT`, `DELETE /v1/account/targets/:targetId/push` (3) | `Account/Targets/Push/{Create,Update,Delete}.php` | `targets.write` | `worker/src/messaging/targets/writes.rs`, `writes/registration.rs` | implemented |
| `POST /v1/account/tokens/email`, `/magic-url`, `/phone`, `/passkey`; `PUT /v1/account/tokens/passkey`; `GET /v1/account/tokens/oauth2/:provider` (6) | `Account/Tokens/{Email/Create,MagicURL/Create,Phone/Create,Passkey/Create,Passkey/Update,OAuth2/Get}.php` | `sessions.write` | `worker/src/account/authenticate/login_tokens.rs`, `phone.rs`, `passkeys.rs`, `oauth2/start.rs` | implemented |

## Advisor

5 declarations. Reports and insights are served by the shared reviews module. **Partial**:
reports are imported data; no route queues an analysis, and no dedicated parity scenario
exists.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/reports`; `GET /v1/reports/:reportId` (2) | `Reports/{XList,Get}.php` | `reports.read` | `worker/src/reviews.rs` | implemented |
| `DELETE /v1/reports/:reportId` | `Reports/Delete.php` | `reports.write` | `worker/src/reviews.rs` | implemented |
| `GET /v1/reports/:reportId/insights`; `GET .../insights/:insightId` (2) | `Insights/{XList,Get}.php` | `insights.read` | `worker/src/reviews.rs` | implemented |

## Alerts

8 declarations, all served by `worker/src/alerts.rs`; `fixtures/alerts-proof.mjs` drives
monitor and alert CRUD, acknowledgement, usage aggregation and project isolation.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/alerts`; `GET`, `PATCH /v1/alerts/:alertId` (3) | `Alerts/{XList,Get,Update}.php` | `alerts.read`, `alerts.write` | `worker/src/alerts.rs` | implemented |
| `GET /v1/monitors`; `GET`, `DELETE /v1/monitors/:monitorId`; `POST /v1/monitors/usage`; `PUT /v1/monitors/usage/:monitorId` (5) | `Monitors/{XList,Get,Delete,Usage/Create,Usage/Update}.php` | `monitors.read`, `monitors.write` | `worker/src/alerts.rs` | implemented |

## Avatars

17 declarations. The account photo, generated artwork and `/v1/avatars/teams/:teamId/photo`
are served. The three legacy aliases under `/v1/teams/:teamId/photo` have **no arm**:
`avatars::matches` only accepts `/v1/avatars/` and `teams::Route` has no `photo` tail.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/avatars/browsers/:code`, `/credit-cards/:code`, `/flags/:code`, `/favicon`, `/image`, `/initials`, `/qr`, `/screenshots` (8) | `Browsers/Get.php`, `CreditCards/Get.php`, `Flags/Get.php`, `Favicon/Get.php`, `Image/Get.php`, `Initials/Get.php`, `QR/Get.php`, `Screenshots/Get.php` | `avatars.read` | `worker/src/avatars/generated.rs` | implemented |
| `GET`, `PUT`, `DELETE /v1/avatars/photo` (3) | `Photo/{Get,Update,Delete}.php` | `avatars.read`, `avatars.write` | `worker/src/avatars/photo.rs` | implemented |
| `GET`, `PUT`, `DELETE /v1/avatars/teams/:teamId/photo` (3) | `Teams/Photo/{Get,Update,Delete}.php` | `teams.read`, `teams.write` | `worker/src/avatars/photo.rs` | implemented |
| `GET`, `PUT`, `DELETE /v1/teams/:teamId/photo` (3, aliases) | `Teams/Photo/{Get,Update,Delete}.php` (`httpAlias`) | `teams.read`, `teams.write` | none — `avatars::matches` excludes `/v1/teams/`; `teams.rs` has no `photo` arm | missing |

## Console

8 API declarations plus 7 HTML redirect registrations made with `Http::get` rather than
`setHttpPath` (so they are outside the 851 count). All in-scope routes are dispatched.
**Partial** because the console also calls Cloud-only resources, regions, plans and
suggestions that have no reference route in this repository (see
`docs/console-api-coverage.md`).

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/console/oauth2-providers`, `/console/scopes/project`, `/console/scopes/organization`, `/console/variables`, `/console/resources` (5) | `OAuth2Providers/XList.php`, `Scopes/{Project,Organization}/XList.php`, `Variables/Get.php`, `Resources/Get.php` | `public`, `projects.read` | `worker/src/console.rs` | implemented |
| `GET /v1/console/templates/email/:templateId` | `Templates/Email/Get.php` | `public` | `worker/src/console/templates.rs` | implemented |
| `GET /versions` | `Versions/Get.php` | `public` | `worker/src/console.rs` | implemented |
| `GET`, `POST`, `DELETE /v1/console/alerts/unsubscribe` | `Alerts/Unsubscribe/Base.php` | `public` | `worker/src/console/alerts.rs` | implemented |
| `GET /`, `/login`, `/register/*`, `/auth/*`, `/invite`, `/recover`, `/mfa` (7, redirects) | `Redirects/{Root,Login,Register,Auth,Invite,Recover,MFA}/Get.php` | `public` | `worker/src/console/redirects.rs` | implemented |

## Databases

207 declarations across four namespaces (`databases`, `tablesdb`, `documentsdb`,
`vectorsdb`) plus `POST /v1/embeddings/text`. **Partial**: reads and writes are broadly
dispatched, but six declarations have no arm, and the RFC records 501 responses for
`search` and geographic filters plus remaining relation/special-type gaps.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `databases`: `GET`, `POST /v1/databases`; `GET`, `PUT`, `DELETE /v1/databases/:databaseId` (5) | `Databases/{XList,Create,Get,Update,Delete}.php` | `databases.read`, `databases.write` | `worker/src/databases.rs` (read), `worker/src/catalog_writes.rs` (write) | implemented |
| `collections`: `GET`, `POST /v1/databases/:databaseId/collections`; `GET`, `PUT`, `DELETE .../:collectionId` (5) | `Databases/Collections/{XList,Create,Get,Update,Delete}.php` | `collections.read`, `collections.write` | `worker/src/collections.rs` (read), `catalog_writes.rs` (write) | implemented |
| `attributes` reads: `GET .../attributes`; `GET`, `DELETE .../attributes/:key` (3) | `Databases/Collections/Attributes/{XList,Get,Delete}.php` | `collections.read`, `collections.write` | `worker/src/collections.rs`, `schema_writes.rs` | implemented |
| `attributes` writes: `POST .../attributes/{type}` and `PATCH .../attributes/{type}/:key` for 18 types (36) | `Databases/Collections/Attributes/*/{Create,Update}.php` (`BigInt`, `Boolean`, `Datetime`, `Email`, `Enum`, `Float`, `IP`, `Integer`, `Line`, `Longtext`, `Mediumtext`, `Point`, `Polygon`, `Relationship`, `String`, `Text`, `URL`, `Varchar`) | `collections.write` | `worker/src/schema_writes.rs` | implemented |
| `PATCH .../attributes/:key/relationship` (1, alias) | `Databases/Collections/Attributes/Relationship/Update.php` | `collections.write` | none — `schema_writes::lookup` only reads `attributes/{type}/:key` | missing |
| `indexes`: `GET`, `POST .../indexes`; `GET`, `DELETE .../indexes/:key` (4) | `Databases/Collections/Indexes/{XList,Create,Get,Delete}.php` | `collections.read`, `collections.write` | `worker/src/collections.rs`, `schema_writes.rs` | implemented |
| `documents`: `GET`, `POST .../documents`; `POST .../documents/query`; `GET`, `PATCH`, `DELETE`, `PUT .../documents/:documentId`; `PATCH`, `DELETE`, `PUT .../documents` (bulk); `PATCH .../:documentId/:attribute/{increment,decrement}` (12) | `Databases/Collections/Documents/{XList,Create,Queries/Create,Get,Update,Delete,Upsert,Bulk/Update,Bulk/Delete,Bulk/Upsert,Attribute/Increment,Attribute/Decrement}.php` | `documents.read`, `documents.write` | `worker/src/records.rs`, `records/writes/*` | implemented |
| `transactions`: `GET`, `POST /v1/databases/transactions`; `GET`, `PATCH`, `DELETE .../:transactionId`; `POST .../:transactionId/operations` (6) | `Databases/Transactions/{XList,Create,Get,Update,Delete,Operations/Create}.php` | `documents.read`, `documents.write` | `worker/src/transactions.rs`, `transactions/operations.rs` | implemented |
| `tablesdb`: `GET`, `POST /v1/tablesdb`; `GET`, `PUT`, `DELETE /v1/tablesdb/:databaseId` (5) | `TablesDB/{XList,Create,Get,Update,Delete}.php` | `databases.read`, `databases.write` | `worker/src/databases.rs`, `catalog_writes.rs` | implemented |
| tables: `GET`, `POST /v1/tablesdb/:databaseId/tables`; `GET`, `PUT`, `DELETE .../:tableId` (5) | `TablesDB/Tables/{XList,Create,Get,Update,Delete}.php` | `collections.read`, `collections.write` | `worker/src/collections.rs`, `catalog_writes.rs` | implemented |
| `columns` reads: `GET .../columns`; `GET`, `DELETE .../columns/:key` (3) | `TablesDB/Tables/Columns/{XList,Get,Delete}.php` | `columns.read`, `columns.write` | `worker/src/collections.rs`, `schema_writes.rs` | implemented |
| `columns` writes: `POST .../columns/{type}` and `PATCH .../columns/{type}/:key` for 18 types (36) | `TablesDB/Tables/Columns/*/{Create,Update}.php` (same 18 types) | `columns.write` | `worker/src/schema_writes.rs` | implemented |
| `PATCH .../columns/:key/relationship` (1, alias) | `TablesDB/Tables/Columns/Relationship/Update.php` | `columns.write` | none — same `:key/relationship` gap | missing |
| indexes: `GET`, `POST .../indexes`; `GET`, `DELETE .../indexes/:key` (4) | `TablesDB/Tables/Indexes/{XList,Create,Get,Delete}.php` | `indexes.read`, `indexes.write` | `worker/src/collections.rs`, `schema_writes.rs` | implemented |
| rows: `GET`, `POST .../rows`; `POST .../rows/query`; `GET`, `PATCH`, `DELETE`, `PUT .../rows/:rowId`; `PATCH`, `DELETE`, `PUT .../rows`; `PATCH .../:rowId/:column/{increment,decrement}` (12) | `TablesDB/Tables/Rows/{XList,Create,Queries/Create,Get,Update,Delete,Upsert,Bulk/Update,Bulk/Delete,Bulk/Upsert,Column/Increment,Column/Decrement}.php` | `rows.read`, `rows.write` | `worker/src/records.rs`, `records/writes/*` | implemented |
| tablesdb transactions: `GET`, `POST /v1/tablesdb/transactions`; `GET`, `PATCH`, `DELETE .../:transactionId`; `POST .../:transactionId/operations` (6) | `TablesDB/Transactions/*` | `rows.read`, `rows.write` | `worker/src/transactions.rs` | implemented |
| `documentsdb`: `GET`, `POST /v1/documentsdb`; `GET`, `PUT`, `DELETE /v1/documentsdb/:databaseId` (5) | `DocumentsDB/{XList,Create,Get,Update,Delete}.php` | `documentsdb.read`, `documentsdb.write` | `worker/src/databases.rs`, `catalog_writes.rs` | implemented |
| documentsdb collections: `GET`, `POST .../collections`; `GET`, `PUT`, `DELETE .../:collectionId` (5) | `DocumentsDB/Collections/{XList,Create,Get,Update,Delete}.php` | `documentsdb.collections.read/write` | `worker/src/collections.rs`, `catalog_writes.rs` | implemented |
| documentsdb documents: `GET`, `POST .../documents`; `POST .../query`; `GET`, `PATCH`, `DELETE`, `PUT .../:documentId`; `PATCH`, `DELETE`, `PUT .../documents`; `PATCH .../:documentId/:attribute/{increment,decrement}` (12) | `DocumentsDB/Collections/Documents/{XList,Create,Queries/Create,Get,Update,Delete,Upsert,Bulk/*,Attribute/Increment,Attribute/Decrement}.php` | `documentsdb.documents.read/write` | `worker/src/records.rs`, `records/writes/*` | implemented |
| `documentsdb` indexes: `GET` list, `GET .../:key` (2) | `DocumentsDB/Collections/Indexes/{XList,Get}.php` | `documentsdb.indexes.read` | `worker/src/collections.rs` | implemented |
| `documentsdb` indexes: `POST`, `DELETE .../:key` (2) | `DocumentsDB/Collections/Indexes/{Create,Delete}.php` | `documentsdb.indexes.write` | none — `schema_writes::lookup` only accepts `databases`/`tablesdb` | missing |
| documentsdb transactions: `GET`, `POST /v1/documentsdb/transactions`; `GET`, `PATCH`, `DELETE .../:transactionId`; `POST .../:transactionId/operations` (6) | `DocumentsDB/Transactions/*` | `documentsdb.documents.read/write` | `worker/src/transactions.rs` | implemented |
| `vectorsdb`: `GET`, `POST /v1/vectorsdb`; `GET`, `PUT`, `DELETE /v1/vectorsdb/:databaseId` (5) | `VectorsDB/{XList,Create,Get,Update,Delete}.php` | `vectorsdb.read`, `vectorsdb.write` | `worker/src/databases.rs`, `catalog_writes.rs` | implemented |
| vectorsdb collections: `GET`, `POST .../collections`; `GET`, `PUT`, `DELETE .../:collectionId` (5) | `VectorsDB/Collections/{XList,Create,Get,Update,Delete}.php` | `vectorsdb.collections.read/write` | `worker/src/collections.rs`, `catalog_writes.rs` | implemented |
| vectorsdb documents: `GET`, `POST .../documents`; `POST .../query`; `GET`, `PATCH`, `DELETE`, `PUT .../:documentId`; `PATCH`, `DELETE`, `PUT .../documents` (10; no numeric routes) | `VectorsDB/Collections/Documents/{XList,Create,Queries/Create,Get,Update,Delete,Upsert,Bulk/*}.php` | `vectorsdb.documents.read/write` | `worker/src/records.rs`, `records/writes/*` | implemented |
| vectorsdb indexes: `GET .../indexes`; `GET .../indexes/:key` (2) | `VectorsDB/Collections/Indexes/{XList,Get}.php` | `vectorsdb.indexes.read` | `worker/src/collections.rs` | implemented |
| vectorsdb indexes: `POST .../indexes`; `DELETE .../indexes/:key` (2) | `VectorsDB/Collections/Indexes/{Create,Delete}.php` | `vectorsdb.indexes.write` | none — same namespace gap | missing |
| vectorsdb transactions: `GET`, `POST /v1/vectorsdb/transactions`; `GET`, `PATCH`, `DELETE .../:transactionId`; `POST .../:transactionId/operations` (6) | `VectorsDB/Transactions/*` | `vectorsdb.documents.read/write` | `worker/src/transactions.rs` | implemented |
| `POST /v1/embeddings/text` | `Embeddings/Text/Create.php` | `embeddings.write` | `worker/src/embeddings.rs` | implemented |

## Functions

34 declarations. **Partial**: the full route family is now dispatched, including
templates, template/VCS deployments and the jobs-service callback. The remaining gap is
behavioral: the Worker build pipeline is native, so a signed jobs event is acknowledged
with `204` but does not apply a remote build result.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `POST /v1/functions`; `GET /v1/functions`; `GET`, `PUT`, `DELETE /v1/functions/:functionId`; `PATCH /v1/functions/:functionId/deployment` (6) | `Functions/{Create,XList,Get,Update,Delete,Deployment/Update}.php` | `functions.read`, `functions.write` | `worker/src/project/compute.rs`, `compute/mutations.rs`, `compute/activation.rs` | implemented |
| Deployments: `POST .../deployments`; `GET` list; `GET`, `DELETE .../:deploymentId`; `GET .../:deploymentId/download`; `GET .../:deploymentId/build/download`; `POST .../deployments/duplicate`; `POST .../:deploymentId/build`; `POST .../:deploymentId/builds/:buildId`; `PATCH .../:deploymentId/status`; `PATCH .../:deploymentId/build`; `PATCH .../:deploymentId` (12) | `Functions/Deployments/{Create,XList,Get,Delete,Download/Get,Duplicate/Create,Status/Update,Update}.php` | `functions.read`, `functions.write` | `worker/src/project/compute/{uploads,downloads,duplicates,deployment_mutation,activation}.rs` | implemented |
| `POST /v1/functions/:functionId/deployments/template`, `/vcs` (2) | `Deployments/{Template,Vcs}/Create.php` | `functions.write` | `worker/src/project/compute.rs`, `compute/remote.rs` | implemented |
| Executions: `POST`, `GET .../executions`; `GET`, `DELETE .../executions/:executionId` (4) | `Executions/{Create,XList,Get,Delete}.php` | `executions.read`, `executions.write` | `worker/src/project/function_executions.rs`, `function_executions/create.rs` | implemented |
| Variables: `GET`, `POST .../variables`; `GET`, `PUT`, `DELETE .../variables/:variableId` (5) | `Variables/{XList,Create,Get,Update,Delete}.php` | `functions.read`, `functions.write` | `worker/src/project/compute/variables.rs` | implemented |
| `GET /v1/functions/runtimes` | `Runtimes/XList.php` | `public` | `worker/src/runtimes.rs`, `project.rs` | implemented |
| `GET /v1/functions/specifications` | `Specifications/XList.php` | `functions.read` | `worker/src/project/compute/descriptors.rs` | implemented |
| `GET /v1/functions/templates`; `GET /v1/functions/templates/:templateId` (2) | `Templates/{XList,Get}.php` | `public` | `worker/src/project/compute/templates.rs` | implemented |
| `POST /v1/jobs/event` | `Jobs/Event/Create.php` | `public` | `worker/src/project/compute/jobs.rs` | implemented |

## GraphQL

3 declarations. **Partial**: the three HTTP routes are dispatched by `graphql.rs`, but the
RFC records 46 fields whose REST handler is still absent, and those fields answer
`general_feature_unsupported`.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/graphql`; `POST /v1/graphql/mutation` (3) | `GraphQL/{Get,Create,Mutation/Create}.php` | `graphql` | `worker/src/graphql.rs`, `graphql/{transport,schema}.rs` | implemented |

## Health

15 declarations. **Partial**: all probes are dispatched; `/v1/health/time` cannot perform
the reference's external UDP NTP check from Workers, which the registry records as
blocked. `worker/src/health.rs` answers from the runtime clock.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/health`, `/anti-virus`, `/cache`, `/certificate`, `/db`, `/geo`, `/pubsub`, `/queue/failed/:name`, `/queue/videos`, `/stats`, `/storage`, `/storage/local`, `/time`, `/usage`, `/version` (15) | `Health/{Get,AntiVirus/Get,Cache/Get,Certificate/Get,DB/Get,Geo/Get,PubSub/Get,Queue/Failed/Get,Queue/Videos/Get,Stats/Get,Storage/Get,Storage/Local/Get,Time/Get,Usage/Get,Version/Get}.php` | `health.read`, `root`, `public` | `worker/src/health.rs` | implemented |

## Locale

8 declarations, all dispatched. **Implemented** at route level; the RFC notes that some
text operators and search remain partial on the catalog lists, which is a behavior gap,
not a missing route.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/locale`; `/codes`; `/continents`; `/countries`; `/countries/eu`; `/countries/phones`; `/currencies`; `/languages` (8) | `Locale/{Get,Codes/XList,Continents/XList,Countries/XList,Countries/EU/XList,Countries/Phones/XList,Currencies/XList,Languages/XList}.php` | `locale.read` | `worker/src/locale.rs` | implemented |

## Messaging

52 declarations, all dispatched. **Partial**: delivery, provider credential rotation and
several side effects remain in the registry; the route table itself is complete.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| Topics: `GET`, `POST /v1/messaging/topics`; `GET`, `PATCH`, `DELETE .../:topicId` (5) | `Topics/{XList,Create,Get,Update,Delete}.php` | `topics.read`, `topics.write` | `worker/src/messaging/topics.rs` | implemented |
| Subscribers: `GET`, `POST .../:topicId/subscribers`; `GET`, `DELETE .../subscribers/:subscriberId` (4) | `Topics/Subscribers/{XList,Create,Get,Delete}.php` | `subscribers.read`, `subscribers.write` | `worker/src/messaging/subscribers.rs` | implemented |
| Messages: `GET /v1/messaging/messages`; `GET`, `DELETE .../:messageId`; `GET .../:messageId/targets`; `POST`, `PATCH /messages/{email,sms,push}[/:messageId]` (10) | `Messages/{XList,Get,Delete,Targets/XList,Email/Create,Email/Update,Sms/Create,Sms/Update,Push/Create,Push/Update}.php` | `messages.read`, `messages.write` | `worker/src/messaging/messages.rs`, `messages/writes.rs` | implemented |
| Providers: `GET /v1/messaging/providers`; `GET`, `DELETE .../:providerId`; `POST`, `PATCH .../{smtp,apns,appwrite,bird-email,bird-sms,fcm,mailgun,msg91,resend,sendgrid,ses,telesign,textmagic,twilio,vonage}[\:providerId]` (33) | `Providers/{XList,Get,Delete,*/Create,*/Update}.php` | `providers.read`, `providers.write` | `worker/src/messaging/providers.rs`, `providers/{smtp,settings}.rs` | implemented |

## Migrations

17 declarations, all dispatched by `worker/src/migrations.rs`. **Partial**: provider
coverage and transfer effects are tracked in the registry; no route is absent.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/migrations`; `GET`, `PATCH`, `DELETE /v1/migrations/:migrationId`; `POST /v1/migrations/{json,csv}/{imports,exports}`, `POST /v1/migrations/csv`; `POST /v1/migrations/{appwrite,firebase,nhost,supabase}`; `GET /v1/migrations/{appwrite,firebase,nhost,supabase}/report` (17) | `Migrations/{XList,Get,Update,Delete,JSON/Imports/Create,JSON/Exports/Create,CSV/Imports/Create,CSV/Exports/Create,Appwrite/Create,Appwrite/Report/Get,Firebase/Create,Firebase/Report/Get,NHost/Create,NHost/Report/Get,Supabase/Create,Supabase/Report/Get}.php` | `migrations.read`, `migrations.write` | `worker/src/migrations.rs`, `migrations/{jobs,providers,transfer}.rs` | implemented |

## Mock

19 declarations, all dispatched: 7 direct mock routes, 9 OAuth2 mock routes and 3 OIDC
mock routes. **Implemented** for the reference test surface.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `POST /v1/mock/api-key-unprefixed`; `GET /v1/mock/github/callback`; `GET /v1/mock/tests/locale`; `GET /v1/mock/tests/avatars/{bad-icon.png,truncated-icon.png,favicon-page,favicon-page-truncated}` (7) | `Mock/{APIKey/Unprefixed/Create,GitHub/Callback/Get,Tests/Locale/Get,Tests/Avatars/*/Get}.php` | `public` | `worker/src/mock.rs` | implemented |
| OAuth2 mock: `GET /v1/mock/tests/general/oauth2`; `/failure`, `/photo`, `/photo-refreshed`, `/success`, `/token`, `/user`, `/user-no-email`, `/user-unverified` (9) | `Mock/Tests/General/OAuth2/{Get,Failure/Get,Photo/Get,Photo/Refreshed/Get,Success/Get,Token/Get,User/Get,User/NoEmail/Get,User/Unverified/Get}.php` | `public` | `worker/src/oauth2_mock.rs` | implemented |
| `GET /v1/mock/tests/general/oauth2/id-token`, `/jwks`; `PATCH /v1/mock/tests/general/oauth2/native` (3) | `Mock/Tests/General/OAuth2/{IdToken/Get,JWKS/Get,Native/Update}.php` | `public` | `worker/src/oidc_mock.rs` | implemented |

## Notifications

3 declarations, all dispatched. **Implemented** at route level; the list is console-only
and the proof covers list/get/update behavior.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/notifications`; `PATCH /v1/notifications/:notificationId`; `GET /v1/notifications/logos/appwrite` (3) | `Notifications/{XList,Update,Logos/Appwrite/Get}.php` | `account`, `public` | `worker/src/notifications.rs` | implemented |

## Organization

16 declarations (organization projects, project keys, transfers). All dispatched.
**Partial**: organization keys and transfers are served, but the Cloud billing/add-on
surface is outside this reference and the registry keeps the module conservative.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/organization/projects`; `GET`, `PATCH`, `DELETE .../:projectId` (5) | `Projects/{XList,Create,Get,Update,Delete}.php` | `projects.read`, `projects.write` | `worker/src/project/directory.rs`, `directory/write.rs` | implemented |
| Keys: `GET`, `POST .../:projectId/keys`; `GET`, `PUT`, `DELETE .../keys/:keyId`; `POST .../keys/ephemeral` (6) | `Projects/Keys/{XList,Create,Get,Update,Delete,Ephemeral/Create}.php` | `keys.read`, `keys.write` | `worker/src/project/keys.rs`, `keys/ephemeral.rs` | implemented |
| Transfers: `GET`, `POST /v1/organization/transfers`; `GET`, `DELETE .../:transferId`; `PATCH .../:transferId/status` (5) | `Transfers/{XList,Create,Get,Delete,Status/Update}.php` | `projects.read`, `projects.write` | `worker/src/project/directory/transfers.rs` | implemented |

## Presences

5 declarations, all dispatched. **Partial**: presence expiry, release events and the
realtime/MQTT coupling are tracked separately; the HTTP CRUD surface is present.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/presences`; `GET`, `PUT`, `PATCH`, `DELETE /v1/presences/:presenceId` (5) | `HTTP/{XList,Get,Upsert,Update,Delete}.php` | `presences.read`, `presences.write` | `worker/src/presences.rs` | implemented |

## Project

132 declarations for the project-settings API. All path shapes are now dispatched,
including LDAP, SMTP and video profiles. **Partial** because the registry and the console
audit still track project-settings proofs as outstanding; there is no route-level gap in
this snapshot.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `DELETE /v1/project`; `GET`, `DELETE /v1/projects/:projectId` (4) | `Project/{Get,Delete}.php` | `project.read`, `project.write` | `worker/src/project.rs`, `project/model.rs` | implemented |
| Keys: `GET`, `POST /v1/project/keys`; `GET`, `PUT`, `DELETE .../:keyId`; `POST /v1/project/keys/ephemeral`, `POST /v1/projects/:projectId/jwts` (12) | `Project/Keys/{XList,Create,Get,Update,Delete,Ephemeral/Create}.php` | `keys.read`, `keys.write` | `worker/src/project/keys.rs`, `keys/ephemeral.rs` | implemented |
| `GET`, `PUT /v1/project/prefs`; `PUT /v1/project/labels`, `PUT /v1/projects/:projectId/labels` (4) | `Project/{Prefs/Get,Prefs/Update,Labels/Update}.php` | `project.read`, `project.write` | `worker/src/project/metadata.rs` | implemented |
| `PATCH /v1/project/auth-methods/:methodId`; `/services/:serviceId[/status]`; `/protocols/:protocolId[/status]`; `PATCH /v1/projects/:projectId/{auth/:methodId,api,service}` (8) | `Project/{AuthMethods,Services,Protocols}/Update.php` | `project.write` | `worker/src/project/controls.rs` | implemented |
| Policies: `GET /v1/project/policies`; `GET .../:policyId`; 35 policy/legacy update paths (37) | `Project/Policies/*/Update.php`, `Project/Policies/{XList,Get}.php` | `policies.read`, `policies.write` | `worker/src/project/policies.rs` | implemented |
| OAuth2: `GET /v1/project/oauth2`; `GET .../:provider`; 11 provider `PATCH` action files (13) | `Project/OAuth2/{XList,Get,*/Update}.php` | `project.oauth2.read`, `project.oauth2.write` | `worker/src/project/oauth2.rs`, `project/oauth2/update.rs` | implemented |
| Platforms: `GET /v1/project/platforms`; `GET`, `DELETE .../:platformId`; creates/updates for web, android, apple, linux, windows plus legacy web aliases (18) | `Project/Platforms/{XList,Get,Delete,Web/*,Android/*,Apple/*,Linux/*,Windows/*}.php` | `platforms.read`, `platforms.write` | `worker/src/project/platforms.rs` | implemented |
| Email templates: `GET`, `PATCH /v1/project/templates/email`; `GET .../:templateId`; `GET`, `PATCH /v1/projects/:projectId/templates/email[/:templateId/:locale]` (6) | `Project/Templates/Email/{XList,Get,Update}.php` | `templates.read`, `templates.write` | `worker/src/project/templates.rs` | implemented |
| Variables: `GET`, `POST /v1/project/variables`; `GET`, `PUT`, `DELETE .../:variableId` (5) | `Project/Variables/{XList,Create,Get,Update,Delete}.php` | `project.read`, `project.write` | `worker/src/project/compute/variables.rs` | implemented |
| Mock phones: `GET`, `POST /v1/project/mock-phones`; `GET`, `PUT`, `DELETE .../:number` (5) | `Project/MockPhone/{XList,Create,Get,Update,Delete}.php` | `mocks.read`, `mocks.write` | `worker/src/project/mocks.rs` | implemented |
| `DELETE /v1/project/sessions`; `DELETE /v1/project/passwords` (2) | `Project/{Sessions,Passwords}/Delete.php` | `users.write` | `worker/src/project.rs` | implemented |
| `PATCH /v1/project/ldap`; `POST /v1/project/ldap/tests`; `PATCH /v1/projects/:projectId/ldap`; `POST .../ldap/tests` (4) | `Project/LDAP/{Update,Tests/Create}.php` | `project.ldap.write` | `worker/src/project/ldap.rs`, `project.rs` | implemented |
| `PATCH /v1/project/smtp`; `POST /v1/project/smtp/tests`; `PATCH /v1/projects/:projectId/smtp`; `POST .../smtp/tests` (4) | `Project/SMTP/{Update,Tests/Create}.php` | `project.write` | `worker/src/project/smtp.rs`, `project.rs` | implemented |
| Video profiles: `GET`, `POST /v1/project/videos/profiles`; `GET`, `PATCH`, `DELETE .../:profileId` and the same five legacy paths (10) | `Project/Videos/Profiles/{XList,Create,Get,Update,Delete}.php` | `project.videos.profiles.read/write` | `worker/src/project/videos.rs`, `project.rs` | implemented |

## Projects

13 declarations for the organization/project control plane (not project settings).
All are dispatched: the directory handles projects, team, stages and schedules;
`project/templates.rs` handles the two email-template delete shapes. **Partial** only
because the module has not been proven as a whole.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/projects`; `PATCH /v1/projects/:projectId` (3) | `Projects/{XList,Create,Update}.php` | `projects.read`, `projects.write` | `worker/src/project/directory.rs`, `directory/write.rs` | implemented |
| `PATCH /v1/projects/:projectId/oauth2` | `Projects/OAuth2/Update.php` | `projects.write` | `worker/src/project/oauth2/update.rs` | implemented |
| `PATCH /v1/projects/:projectId/team` | `Projects/Team/Update.php` | `projects.write` | `worker/src/project/directory/team.rs` | implemented |
| `PATCH /v1/projects/:projectId/auth/mock-numbers` | `Projects/Auth/MockNumbers/Update.php` | `projects.write` | `worker/src/project/directory.rs` | implemented |
| `GET /v1/projects/:projectId/stages`; `PATCH .../stages/:stageId` (2) | `Stages/{XList,Update}.php` | `stages.read`, `stages.write` | `worker/src/project/directory/stages.rs` | implemented |
| `GET`, `POST /v1/projects/:projectId/schedules`; `GET .../schedules/:scheduleId` (3) | `Schedules/{XList,Create,Get}.php` | `schedules.read`, `schedules.write` | `worker/src/project/directory/schedules.rs` | implemented |
| `DELETE /v1/projects/:projectId/templates/email`; `DELETE .../templates/email/:type/:locale` (2) | `Projects/Templates/Email/Delete.php` | `projects.write` | `worker/src/project/templates.rs`, `project.rs` | implemented |

## Proxy

12 declarations, all dispatched by `worker/src/project/proxy.rs` and its
`mutation`/`dns`/`edge` submodules. `scenarios/proxy-rules.json` is the only e2e suite the
coverage audit marks **Covered**.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/proxy/rules`; `GET`, `DELETE .../:ruleId`; `POST .../{api,function,redirect,site}`; `PATCH .../:ruleId/{function,redirect,site,status,verification}` (12) | `Proxy/Rules/{XList,Get,Delete,API/Create,Function/Create,Function/Update,Redirect/Create,Redirect/Update,Site/Create,Site/Update,Status/Update}.php` | `rules.read`, `rules.write` | `worker/src/project/proxy.rs`, `proxy/{mutation,dns,edge}.rs` | implemented |

## Reviews

23 declarations, all dispatched by `worker/src/reviews.rs`. **Partial**: the proof
documents that no route queues an analysis and repository tokens answer 501; the rest of
the repository/review/finding/learning/report surface is present.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/reviews`; `GET /v1/reviews/authors`, `/categories`, `/learnings`; `DELETE .../learnings/:learningId`; `GET`, `POST /v1/reviews/repositories`; `DELETE .../repositories/:repositoryId`; `PATCH .../repositories/:repositoryId/strength`; `POST .../tokens`, `/usage`; `GET`, `POST .../learnings`; `GET .../pulls/:pullNumber/reviews`; `GET`, `PATCH .../pulls/:pullNumber/findings[/status]`; `PATCH /v1/reviews/installations/:installationId`; `GET /v1/reviews/:reviewId`; `GET`, `POST .../:reviewId/events`; `PATCH .../:reviewId/status`, `/tier`; `POST .../:reviewId/usage` (23) | `Reviews/*`, `Repositories/*`, `Installations/Update.php`, `Learnings/*`, `Authors/XList.php`, `Categories/XList.php` | `reviews.read`, `reviews.write`, `public` | `worker/src/reviews.rs`, `reviews/{repository,review,learning,report,query}.rs` | implemented |

## S3

Four route entries on the dynamic `/v1/s3/*` path: `GET`, `PUT`, `POST`, `DELETE`. The
reference registers `GET`, `PUT`+`POST` and `DELETE`; `HEAD` is handled inside `GET`.
All are dispatched. **Partial**: multipart, folder and some copy operations return
`501 NotImplemented`; the gateway proof covers signature/auth and object operations.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET` (incl. `HEAD`), `PUT`, `POST`, `DELETE` on `/v1/s3` and `/v1/s3/*` (4 route entries) | `S3/{Get,Create,Delete}.php` (`Base.php`) | `public` | `worker/src/s3.rs`, `s3/{auth,xml}.rs` | implemented |

## Sites

27 declarations. **Partial**: site/deployment/log/variable CRUD and the template/VCS
deployment variants are dispatched; the remaining gaps are behavioral (static-site
delivery and remote build effects).

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `POST /v1/sites`; `GET /v1/sites`; `GET`, `PUT`, `DELETE /v1/sites/:siteId`; `PATCH .../deployment` (6) | `Sites/{Create,XList,Get,Update,Delete,Deployment/Update}.php` | `sites.read`, `sites.write` | `worker/src/project/compute.rs`, `compute/mutations.rs`, `compute/activation.rs` | implemented |
| Deployments: `POST`, `GET .../deployments`; `GET`, `DELETE .../:deploymentId`; `GET .../:deploymentId/download`; `POST .../deployments/duplicate`; `PATCH .../:deploymentId/status` (7) | `Sites/Deployments/{Create,XList,Get,Delete,Download/Get,Duplicate/Create,Status/Update}.php` | `sites.read`, `sites.write` | `worker/src/project/compute/{uploads,downloads,duplicates,deployment_mutation}.rs` | implemented |
| `POST /v1/sites/:siteId/deployments/template`, `/vcs` (2) | `Deployments/{Template,Vcs}/Create.php` | `sites.write` | `worker/src/project/compute.rs`, `compute/remote.rs` | implemented |
| Logs: `GET /v1/sites/:siteId/logs`; `GET`, `DELETE .../logs/:logId` (3) | `Logs/{XList,Get,Delete}.php` | `log.read`, `log.write` | `worker/src/project/site_logs.rs` | implemented |
| `GET /v1/sites/specifications`; `GET /v1/sites/frameworks` (2) | `Specifications/XList.php`, `Frameworks/XList.php` | `sites.read`, `public` | `worker/src/project/compute/descriptors.rs`, `project.rs` | implemented |
| `GET /v1/sites/templates`; `GET /v1/sites/templates/:templateId` (2) | `Templates/{XList,Get}.php` | `public` | `worker/src/project/compute/templates.rs` | implemented |
| Variables: `GET`, `POST .../variables`; `GET`, `PUT`, `DELETE .../:variableId` (5) | `Sites/Variables/{XList,Create,Get,Update,Delete}.php` | `sites.read`, `sites.write` | `worker/src/project/compute/variables.rs` | implemented |

## Storage

14 declarations, all dispatched. **Partial**: ACL, encryption, compression, preview and
push are implemented, but antivirus and `zstd` compression are not; the RFC records those
behavior gaps. No route is absent.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| Buckets: `GET`, `POST /v1/storage/buckets`; `GET`, `PUT`, `DELETE .../:bucketId` (5) | `Buckets/{XList,Create,Get,Update,Delete}.php` | `buckets.read`, `buckets.write` | `worker/src/storage.rs`, `storage/buckets.rs` | implemented |
| Files: `GET`, `POST .../:bucketId/files`; `GET`, `PUT`, `DELETE .../:fileId`; `GET .../download`, `/view`, `/preview` (8) | `Buckets/Files/{XList,Create,Get,Update,Delete,Download/Get,View/Get,Preview/Get}.php` | `files.read`, `files.write` | `worker/src/storage.rs`, `storage/files/*` | implemented |
| `GET /v1/storage/buckets/:bucketId/files/:fileId/push` | `Buckets/Files/Push/Get.php` | `public` | `worker/src/storage/push.rs` | implemented |

## Teams

13 declarations, all dispatched. **Partial**: invitations, photos and realtime effects
remain in the registry; the CRUD/membership surface is complete.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/teams`; `GET`, `PUT`, `DELETE /v1/teams/:teamId` (5) | `Teams/{XList,Create,Get,Name/Update,Delete}.php` | `teams.read`, `teams.write` | `worker/src/teams.rs` | implemented |
| `GET`, `PUT /v1/teams/:teamId/prefs` (2) | `Preferences/{Get,Update}.php` | `teams.read`, `teams.write` | `worker/src/teams.rs` | implemented |
| Memberships: `GET`, `POST .../:teamId/memberships`; `GET`, `PATCH`, `DELETE .../:membershipId`; `PATCH .../:membershipId/status` (6) | `Memberships/{XList,Create,Get,Update,Delete,Status/Update}.php` | `teams.read`, `teams.write`, `public` | `worker/src/teams/memberships.rs`, `memberships/invitation.rs` | implemented |

## Tokens

5 declarations, all dispatched by `worker/src/storage/tokens.rs`. **Partial**: the file
token surface is present; there is no dedicated route proof, and the registry still
carries token semantics as partial.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/tokens/buckets/:bucketId/files/:fileId`; `GET`, `PATCH`, `DELETE /v1/tokens/:tokenId` (5) | `Tokens/{Buckets/Files/Create,Buckets/Files/XList,Get,Update,Delete}.php` | `tokens.read`, `tokens.write` | `worker/src/storage/tokens.rs`, `storage/tokens/jwt.rs` | implemented |

## Usage

2 declarations, both dispatched. **Partial**: aggregation is served; metering completeness
is tracked in the registry and the console audit.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/usage/events`; `GET /v1/usage/gauges` (2) | `Usage/{Events,Gauges}/XList.php` | `usage.read` | `worker/src/usage.rs` | implemented |

## Users

47 declarations. **Partial**: all route shapes are now dispatched, including
user-scoped MFA mutations and passkeys. The remaining gaps are behavioral (MFA effects on
MQTT/realtime and some credential metadata).

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| Create: `POST /v1/users`, `/argon2`, `/bcrypt`, `/md5`, `/sha`, `/phpass`, `/scrypt`, `/scrypt-modified` (8) | `Users/{Create,Argon2/Create,Bcrypt/Create,MD5/Create,SHA/Create,PHPass/Create,Scrypt/Create,Scrypt/Modified/Create}.php` | `users.write` | `worker/src/account/users/create.rs` | implemented |
| `GET /v1/users`; `GET`, `DELETE /v1/users/:userId` (3) | `Users/{XList,Get,Delete}.php` | `users.read`, `users.write` | `worker/src/account/users.rs` | implemented |
| Properties: `PATCH .../email`, `/impersonator`, `/name`, `/password`, `/phone`, `/prefs`, `/status`, `/verification`, `/verification/phone`; `PUT .../labels`; `GET .../prefs` (11) | `Users/{Email,Impersonator,Name,Password,Phone,Prefs,Status,Verification,Verification/Phone,Labels}/Update.php`, `Users/Prefs/Get.php` | `users.read`, `users.write` | `worker/src/account/users/{update,security}.rs` | implemented |
| `GET /v1/users/identities`; `DELETE .../identities/:identityId` (2) | `Users/Identities/{XList,Delete}.php` | `users.read`, `users.write` | `worker/src/account/identities.rs` | implemented |
| `GET /v1/users/:userId/memberships` | `Users/Memberships/XList.php` | `users.read` | `worker/src/teams/memberships.rs` | implemented |
| `POST /v1/users/:userId/jwts` | `Users/JWTs/Create.php` | `users.write` | `worker/src/account/jwts.rs` | implemented |
| Sessions: `GET`, `POST .../:userId/sessions`; `DELETE .../:userId/sessions[/:sessionId]` (4) | `Users/Sessions/{XList,Create,Bulk/Delete,Delete}.php` | `users.sessions.read`, `users.sessions.write` | `worker/src/account/user_sessions.rs` | implemented |
| Targets: `GET`, `POST .../:userId/targets`; `GET`, `PATCH`, `DELETE .../:targetId` (5) | `Users/Targets/{XList,Create,Get,Update,Delete}.php` | `users.read`, `users.write` | `worker/src/messaging/targets.rs` | implemented |
| `POST /v1/users/:userId/tokens` | `Users/Tokens/Create.php` | `users.write` | `worker/src/account/users/token.rs` | implemented |
| `GET /v1/users/:userId/mfa/factors`; `GET .../mfa/challenges/:challengeId` (2) | `Users/MFA/{Factors/XList,Challenges/Get}.php` | `users.read` | `worker/src/account/mfa/{factors,challenges}.rs` | implemented |
| `DELETE .../mfa/authenticators/:type`; `PATCH .../mfa`; `GET`, `PATCH`, `PUT .../mfa/recovery-codes` (5) | `Users/MFA/{Authenticators/Delete,Update,RecoveryCodes/Get,RecoveryCodes/Create,RecoveryCodes/Update}.php` | `users.write` | `worker/src/account/users/mfa.rs` | implemented |
| Passkeys: `GET /v1/users/:userId/passkeys`; `GET`, `PATCH`, `DELETE .../passkeys/:passkeyId` (4) | `Users/Passkeys/{XList,Get,Update,Delete}.php` | `users.read`, `users.write` | `worker/src/account/users/passkeys.rs` | implemented |

## VCS

26 declarations. All path shapes are dispatched by `worker/src/vcs.rs`. **Partial**:
provider-specific side effects, deployment authorization and the console
`updateExternalDeployments` path remain under review in the registry; one route
(`PATCH /v1/vcs/github/installations/:installationId/repositories/:repositoryId`) is
handled by `vcs::ExternalDeployment`.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET /v1/vcs/installations`; `GET`, `DELETE .../installations/:installationId`; `GET .../namespaces`; `GET /v1/vcs/{github,gitlab,gitea,bitbucket,entire,origin}/authorize`, `/callback`; `POST .../events`; GitHub `providerRepositories` list/create/get; `/branches`, `/contents`, `/detection`; `POST .../detections`; `PATCH .../repositories/:repositoryId` (26) | `VCS/{Authorize,Callback,*/Authorize,*/Callback,*/Events,Installations,Installations/Namespaces,Installations/Repositories/*,GitHub/Authorize/External/Update}.php` | `vcs.read`, `vcs.write`, `public` | `worker/src/vcs.rs` | implemented |

## Videos

25 declarations, all dispatched by `worker/src/videos.rs` and its
`api`/`data`/`playback`/`query`/`storage` submodules.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/videos`; `GET /v1/videos/codecs`; `GET`, `PUT`, `DELETE /v1/videos/:videoId`; renditions `GET`, `POST`, `GET`, `DELETE`; captions `GET`, `POST`, `PATCH`, `DELETE`; `GET` timelines/thumbnails; HLS/DASH/CMAF manifests, playlists and segments (25) | `Videos/*` (`Captions/*`, `Codecs/XList.php`, `Renditions/*`, `Outputs/*`, `Thumbnails/Get.php`, `Timelines/Get.php`) | `videos.read`, `videos.write`, playback scopes | `worker/src/videos.rs`, `videos/{api,data,playback,query,storage}.rs` | implemented |

## Webhooks

12 declarations. The `/v1/webhooks` family is fully dispatched; the project-scoped
`/v1/projects/:projectId/webhooks` family has **no arm** (`webhooks::matches` only accepts
`/v1/webhooks`). **Partial**.

| Method / path | Reference action files | Scope | Rust handler | Status |
|---|---|---|---|---|
| `GET`, `POST /v1/webhooks`; `GET`, `PUT`, `DELETE .../:webhookId`; `PATCH .../:webhookId/secret` (6) | `Webhooks/{XList,Create,Get,Update,Delete,Secret/Update}.php` | `webhooks.read`, `webhooks.write` | `worker/src/webhooks.rs`, `webhooks/{catalogue,delivery,query,url}.rs` | implemented |
| `GET`, `POST /v1/projects/:projectId/webhooks`; `GET`, `PUT`, `DELETE .../:webhookId`; `PATCH .../:webhookId/signature` (6) | `Webhooks/{XList,Create,Get,Update,Delete,Secret/Update}.php` (`/v1/projects/...` aliases) | `webhooks.read`, `webhooks.write` | none — no project-scoped arm | missing |

## Out of scope

These surfaces are intentionally outside this map. They have no reference HTTP action
under `src/Appwrite/Platform/Modules/**`, so there is nothing to map one-to-one:

- **Console frontend** (`apps/console`): the Bun/TanStack application and its 512 route
  sources. The Worker serves console redirects and console API routes; it does not bundle
  or render the frontend.
- **Cloud control plane** (from `docs/console-api-coverage.md`): `domains`, Cloud
  billing/organization add-ons, `agent`, `apps`, `postgresql`, `mysql`, `analytics`,
  OAuth2 provider-server consent/token/PAR, `waf`, `backups`, `affiliates`, `manager`,
  `activities`, `zero`, `growth`. These are Appwrite Cloud APIs, not routes in this fork;
  they cannot be implemented from this reference.
- **Protocol surfaces**: `/v1/realtime` (WebSocket) and MQTT are dispatched before
  `dispatch_rest` in `worker/src/lib.rs` and are tracked by `realtime.rs`, `mqtt/*` and
  the `realtime-*` scenarios, not by this HTTP module map.
- **Workers and CLI tasks** (`src/Appwrite/Platform/Workers/**`,
  `src/Appwrite/Platform/Tasks/**`, `bin/**`): not HTTP declarations.

## Counts by status

Service-level rollup (30 reference modules):

| Status | Services | Count |
|---|---|---:|
| implemented | Alerts, Locale, Mock, Notifications, Proxy, Videos | 6 |
| partial | Account, Advisor, Avatars, Console, Databases, Functions, GraphQL, Health, Messaging, Migrations, Organization, Presences, Project, Projects, Reviews, S3, Sites, Storage, Teams, Tokens, Usage, Users, VCS, Webhooks | 24 |
| missing | none (every module has at least one dispatched route) | 0 |
| out of scope | none under `Modules/**`; see [Out of scope](#out-of-scope) for the console/Cloud surface outside it | 0 |
| **total** | | **30** |

Route-level rollup (851 declarations; `Console` redirects and protocol surfaces excluded):

| Metric | Count | Share |
|---|---:|---:|
| route has a dispatcher arm and handler | 836 | 98.2 % |
| route has no arm (`general_route_not_found`) | 15 | 1.8 % |
| **total** | **851** | **100 %** |

Missing declarations by service:

| Service | Missing | Routes |
|---|---:|---|
| Databases | 6 | DocumentsDB/VectorsDB index writes (4), relationship-update aliases (2) |
| Webhooks | 6 | `/v1/projects/:projectId/webhooks` family |
| Avatars | 3 | `/v1/teams/:teamId/photo` aliases |
| **Total** | **15** | |

## Biggest remaining gaps

1. **Database write parity (6 routes).** DocumentsDB and VectorsDB index creates/deletes
   are rejected by `schema_writes::lookup` (only `databases`/`tablesdb`), and the
   `attributes/:key/relationship` and `columns/:key/relationship` aliases do not match
   that lookup's `type/:key` shape. Beyond routes, `search` and geographic filters still
   answer 501.
2. **Project-scoped webhooks (6 routes).** `webhooks.rs` accepts only `/v1/webhooks`;
   the `/v1/projects/:projectId/webhooks` aliases in the same reference action files are
   not dispatched. The existing proof covers the canonical family only.
3. **Team photo aliases (3 routes).** `/v1/avatars/teams/:teamId/photo` is handled, but
   the `/v1/teams/:teamId/photo` aliases are outside `avatars::matches` and `teams::Route`
   has no `photo` tail.

The compute templates/jobs, project SMTP/LDAP/video profiles and users MFA/passkey routes
are now dispatched by `worker/src/project/compute/{templates,jobs,remote}.rs`,
`worker/src/project/{smtp,ldap,videos}.rs` and
`worker/src/account/users/{mfa,passkeys}.rs`; they are no longer in the missing list.
Their behavioral proofs are still outstanding.

Behavioral gaps that do not remove a route, but keep services **partial**: database
`search`/geo filters (501), Storage antivirus and `zstd` (501/unsupported), GraphQL's 46
unported fields, realtime/MQTT limits and session revocation, usage metering, and the
migration provider/transfer effects. See `docs/migration-status.md`,
`docs/e2e-coverage.md` and `rfc/migration-rust-cloudflare.md` for the latest evidence.