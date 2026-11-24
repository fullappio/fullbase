# Code review and advisor API proof

Proves `crates/fullboard/worker/src/reviews.rs` (and its `reviews/*` modules) against the real
Worker, over the D1 schema in `crates/fullboard/worker/migrations/0109_reviews.sql`.

## What is exercised

- **Repository CRUD**: `POST /v1/reviews/repositories` (201, derived id, `strength` default
  `normal`), `GET` (list with `total`), `PATCH .../strength`, duplicate create (409
  `review_repository_already_exists`), non-numeric `providerRepositoryId` and unknown strength
  (400), installation of another project or missing (404 `installation_not_found`), non-GitHub
  installation (400), and `DELETE` (204) which keeps the reviews the repository queued.
- **Installation update**: `PATCH /v1/reviews/installations/:installationId` (200 with
  `reviewNewRepositories`), another project's installation (404), non-boolean (400).
- **Review lifecycle** (internal secret API): processing requires `headSha`/`baseSha`, completed
  requires `verdict`/`tier` and validates findings before writing, an ended review answers 409
  `review_status_invalid`, a superseded/queued review cannot be regraded, events and usage are
  accepted in batches (204) and invalid entries answer 400.
- **Findings and learnings**: pull findings read back with `providerCommentId`/`suggestion`/`dropReason`
  nullability, `PATCH .../findings/status` honours `from` (a dropped finding keeps its status),
  learnings are created, listed by the service and the project, deleted (404 on the second
  delete), an over-long `sourceUrl` is stored empty.
- **Pagination**: `limit`, `total=false`, `cursorAfter`, `startsWith`, ordering by `$sequence`,
  invalid limit/attribute (400) and an unknown cursor (404 `general_cursor_not_found`).
- **Authors and categories**: aggregation over completed reviews only, dropped findings excluded,
  latest review tier, `approvedFirst`, range validation (400 for `1y`).
- **Isolation and scopes**: another project lists nothing and cannot read a review, repository
  or report of this one; a read-only key cannot write (401 `general_unauthorized_scope`); a
  missing project is 404, a key without a project header is 403, an anonymous call is 401.
- **Reports and insights**: read-only over imported rows (list/get with nested insights,
  filter by `type`/`severity`), no create route (404), `DELETE` cascades insights and publishes
  the `reports.[reportId].delete` event.
- **Analysis limitation**: there is no `POST /v1/reviews` — reviews are queued by the VCS webhook,
  which is not ported — so an imported review stays `queued` and is never completed or given a
  summary here. `POST .../tokens` answers 501 `general_service_unsupported` because the GitHub
  App client is not ported, and `POST .../usage` (comment chats) answers 404
  `review_chat_not_found` because no chat is ever queued. A second Worker boot without
  `_APP_REVIEWS_SECRET` proves reviews are off: enrollment and installation updates answer 403
  `general_service_disabled`, and every internal route answers 401.

## Decisions

- Reviews, findings, learnings, events and usage are project tables; repositories, installations,
  reports and insights are platform tables, matching the reference split. Every read is scoped by
  `project_id`, and imported rows keep their reference `$sequence` through the per-project
  sequence table.
- Reports and insights are only what an import wrote. The API never derives an analysis from
  reviews, and no endpoint creates a report or an insight.
- Installations are shared with VCS as in the reference, which keeps one installations
  collection: a repository may be enrolled through `platform_review_installations` or through a
  VCS-only `platform_vcs_installations` row, which the reviews API mirrors into its table so the
  repository foreign key holds. `PATCH /v1/reviews/installations/:installationId` writes
  `reviewNewRepositories` to both tables.
- The GitHub reachability check of `POST /reviews/repositories` cannot run without the VCS client.
  Creation validates installation ownership, provider, numeric repository id and uniqueness, then
  stores the row; the reachability check is the remaining gap.
- `sourceUrl` validation is syntactic plus a private-host rejection offline; the reference also
  asks the domain registry and the DNS resolver.

## Run

Build the Worker, apply the migrations to a fresh local D1, then run the proof. The proof seeds
its own projects, keys and imported rows; it needs no fixture JSON.

```sh
cd crates/fullboard/worker
CARGO_TARGET_DIR=/tmp/fullboard-reviews-target RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-reviews-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-reviews-state

cd ../../..
node crates/fullboard/migration/fixtures/reviews-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-reviews-state/v3
```

The proof prints a JSON summary (`suite: reviews-proof`, `status: passed`, one entry per
scenario) and exits non-zero on the first failed assertion.