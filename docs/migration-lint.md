# D1 migration lint — `crates/fullboard/worker/migrations`

Read-only audit. No migration, Rust source, configuration, RFC, or existing document was changed.

| | |
|---|---|
| Scope | All SQL under `crates/fullboard/worker/migrations/`; cross-checks against `crates/fullboard/worker/src/**` and `src/workers/**` |
| Migration snapshot | 2026-11-24T23:09:37Z, 123 files, aggregate SHA-256 of the sorted per-file hashes `b8bbedbf078bebe6616dc05b2937c7a4c1c53992ba9cca229c96b02b85370a4a` |
| Repository snapshot | HEAD `fd8095617e` plus the working tree; `0104`, `0107`, `0109`, `0111`, `0112`, `0118`, `0130`–`0134`, `0136`–`0138` were edited/added while this audit was running and were re-snapshotted |
| Verification | 867 statements executed in SQLite 3.45.1 with `PRAGMA foreign_keys=ON`; 865 apply and **2 fail at `0134_relation_validation.sql`**. `EXPLAIN QUERY PLAN` used for cleanup and lookup paths. 883 static Rust SQL literals prepared against the schema without the two failed triggers |
| Not executed | Any remote D1/Miniflare deployment, any migration application, any write. The local `.wrangler` D1 database is at `0099_list_cache.sql` (99 rows), not at this snapshot |
| Audience | Migration author / on-call operator. Line numbers are a snapshot; prefer the cited object name when a file moves |

## 0. Verdict

The set is internally coherent through `0133` and the migration files parse except for one blocking defect, but `0134` does not compile. The main risks are **a migration that cannot be applied**, write amplification in triggers, unbounded retention, and tenant-uniqueness mistakes.

The most important problems:

1. **`0134_relation_validation.sql` does not apply.** Both triggers use `RAISE(ABORT, 'literal:' || NEW.id)`, which SQLite rejects with `near "||": syntax error`. `wrangler d1 migrations apply` stops at `0134`; `0136`–`0138` never apply.
2. Project deletion still ends in a cascade: the deletion worker stops at the first short/empty tenant table and then deletes the project row, whose FKs cascade every remaining row on a single-threaded 10 GB D1 database.
3. The `0130` outbox rebuild fixes rowid reuse for non-empty tables but cannot recover an already-deleted high-water, and it copies/deletes/restores every outbox and ledger row in one migration; its webhook scratch list also loses `claim_token`.
4. The current `0106` fixed the webhook cascade, but the fix edits an already-authored migration; a database that applied the old file will not run it again.
5. The record-fulltext and cleanup-index findings from the earlier snapshot are fixed by `0132_record_search_index.sql` and `0132_cleanup_indexes.sql`/`0137`; those fixes are not reachable until `0134` is corrected.

## 1. Inventory

| Object | Count | Notes |
|---|---:|---|
| Migration files | 123 | `0001`–`0134`, `0136`–`0138`; two files share number `0132` |
| SQL statements | 867 | 865 apply; 2 fail at `0134` |
| Application tables | 151 | All 151 `STRICT` (intended count; `0138` applies after `0134` in a clean set) |
| FTS5 virtual tables | 13 | `platform_*_search` |
| FTS shadow tables | 64 | `*_config`, `*_content`, `*_data`, `*_docsize`, `*_idx`; `platform_record_search` is external-content and has no `_content` shadow |
| Total `sqlite_master` tables | 228 | 151 application + 13 virtual + 64 shadow |
| Views | 21 | |
| Explicit indexes | 190 | Does not count implicit PK/UNIQUE autoindexes |
| Triggers | 176 created now | 178 intended; the two `0134` triggers fail |
| Largest SQL statement | 3,419 bytes | `0118_alerts.sql:1`; far below D1's 100 KB limit |
| Largest column count | 43 | `platform_monitors`; below D1's 100-column limit |

Trigger density is high: `platform_users` has 18 triggers, `platform_proxy_rules` 9, `platform_compute_resources` 8, `platform_data_records` 8, `platform_identities` 5, `platform_legacy_identity_emails` 5, `platform_collection_schema` 6, `platform_compute_deployments` 6, `platform_outbox` 6. On a single-threaded D1 database, every additional trigger is on the critical path of every write.

The counts above are the **intended** full set. Because `0134` fails, an actual apply stops after `0133`: the two `0134` triggers are absent, and the `0136`–`0138` columns/table/index (`encryption_envelope`, `source_sequence`, `platform_worker_jobs` leases, `platform_schedule_claims`) are not created.

## 2. Numbering, naming and collisions

- **Duplicates:** none. `0001` … `0131` contains no duplicate number.
- **Gaps:** `0102`, `0113`, `0115`, `0116`, `0117`, `0135`, and the whole `0120`–`0129` block are missing. `0104` exists. `0132` is used twice (`0132_cleanup_indexes.sql` and `0132_record_search_index.sql`). `git log --diff-filter=D -- 'crates/fullboard/worker/migrations/*.sql'` returns no deleted file, so these are authoring gaps, not removed history. Wrangler tracks applied files by filename; do not renumber an applied file.
- **Documentation drift:** `docs/deployment.md` still says 112 files and seven gaps including `0103`. The current tree has 123 files, `0103`/`0104` exist, and the gaps are the five listed above plus `0120`–`0129` and `0135`. This is not a migration defect and no existing document was edited here.
- **Stale local state:** `.wrangler/state/v3/d1/.../*.sqlite` has 99 applied migrations, newest `0099_list_cache.sql`; 24 current files are not applied locally. Routes using later tables will fail until `wrangler d1 migrations apply` runs. `docs/deployment.md` already describes this class of drift.
- **Current collisions:** none. The final schema has no duplicate table, view, index, or trigger name; no trigger points at a missing relation.
- **Redefinitions:** many object names are defined more than once. All are intentional replacements preceded by `DROP`/`DROP VIEW` or by a table rebuild: `0025`→`0026`→`0027` email/account tokens, `0028` contact trigger, `0030` session trigger, `0036`/`0037` proxy hostname objects, `0046`/`0051` function-job triggers, `0048`/`0049` compute variables, `0066`/`0067`/`0101` messaging targets view, `0069`/`0100` messaging triggers, `0074`/`0076`/`0097` realtime ACL trigger, the 26 outbox-writing triggers plus three outbox indexes in `0130`, the six record-search triggers replaced by `0132_record_search_index.sql`, and the `0104` identity owner guards. This is safe when applied once in order, but fragile under any replay mechanism that re-executes files or statements without the Wrangler ledger.

## 3. Migration ordering and Rust usage

- **No forward table references.** Every table/view referenced by a migration is created earlier in the same or an earlier file. 865 of 867 statements execute in order; the two failures are the `0134` triggers, not ordering.
- **No missing static table/column after the current set.** 883 static SQL literals extracted from the Worker were prepared against the schema excluding the two failed triggers. The 13 prepare failures are CTE names (`marker`, `inputs`, `chosen`, `job`) or dynamic format fragments, not missing schema objects.
- **Late fixes landed during the audit.** `0104_identity_email_ownership.sql` adds the identity-email owner guard, `0106_webhooks.sql` now detaches deliveries from the outbox, `0111_project_platform.sql` adds the project-deletion job table, and `0112_vcs.sql` adds the VCS lock claim. `0130`/`0131` rebuild the outbox and relations. These are evaluated below rather than assumed correct because they target known bugs.
- **A fix that is wired but still falls back to the cascade.** `0111:63-75` creates `platform_project_deletions`; `project/deletions.rs` implements `enqueue`/`advance`/`advance_pending`, and `project/directory/write.rs:250-255`/`project.rs:501-507` call them. The `advance()` loop breaks on the first table with fewer than `BATCH` rows, including an empty table, so it can advance to `stage='project'` and trigger the old cascade before draining the tenant (M-03). The migration alone does not fix project deletion; the loop needs the test and correction described there.
- **One transient gap during the audit.** `platform_vcs_pkce` was briefly absent from `0112_vcs.sql` while that file was being edited; the current snapshot includes it at `0112_vcs.sql:79`. Deployments using an earlier revision of `0112` will fail VCS PKCE authorization. Recheck the applied file hash before promoting.
- **`platform_video_profiles` moved between migrations.** `0107_videos.sql` creates renditions with `profile_id` (`0107:53-80`) but the profile table is now created later in `0111_project_platform.sql:44-57`. There is no FK, so this applies. It is a logical/module-boundary smell: a future FK cannot be added in `0107`, and the video schema is split across two unrelated migrations.
- **Tables with no producer in this Worker.** `platform_notifications`, `platform_usage_events`, `platform_monitor_usage_metrics` and `platform_monitor_probe_signals` are read by the Worker but no `INSERT` exists under `crates/fullboard/worker/src`. They can only be populated by imports/another process today. This is a completeness issue, not a migration failure, but it makes the alert/usage features silently empty and leaves retention ownership undefined.

## 4. Findings

Severity is about the self-hosted/production impact of the schema and the code paths that use it, not about whether the DDL is syntactically valid.

### Critical

#### M-00 — `0134_relation_validation.sql` does not compile

**Where:** `0134_relation_validation.sql:19` and `:32`:

```sql
SELECT RAISE(ABORT, 'relationship_value_invalid:' || NEW.parent_id);
```

**Impact:** SQLite's `RAISE()` accepts a string literal, not an expression. `||` is a syntax error (`near "||": syntax error`). The migration transaction aborts at `0134`, so `0134`, `0136`, `0137` and `0138` never apply. The Worker then runs against a database missing the relation guards, the upload-envelope columns, the outbox retention index and `platform_schedule_claims`; the failure surfaces at deploy time, not in review. This was reproduced by replaying all 867 statements: 865 apply, exactly these two fail.

**Fix:** Use a constant message, `SELECT RAISE(ABORT, 'relationship_value_invalid');` in both triggers. If the record ID must be reported, return a generic 400 from the write path and carry the ID in the API layer, or use a `CHECK`-friendly separate column; SQLite cannot format a dynamic RAISE message. Add a CI step that applies the full migration set to a fresh SQLite/D1 instance and fails on any statement error.

#### M-01 — Resolved in this snapshot by `0132_record_search_index.sql`

**Where:** old design `0103_record_query_operators.sql:12-20,40-171`; replacement `0132_record_search_index.sql`.

**Status:** The replacement removes the `UNINDEXED`-key FTS table, adds `platform_record_search_index` with a unique `(project_id,database_id,collection_id,record_id,attribute)` tuple and a `(project_id,database_id,collection_id,record_id)` lookup index, keys an external-content FTS5 table only by `search_rowid`, deletes by that rowid, and moves fulltext backfill to the `platform_schema_jobs` pipeline. This closes the per-write full scan and the collection-wide rebuild trigger. `EXPLAIN` on a record write now seeks the mapping table instead of scanning the FTS table.

**Residual to prove:** the new schema-job batching in `schema_writes/jobs.rs` must be load-tested on a large collection; the migration was applied cleanly in replay, but no large-data test ran here. Keep the regression test from the original finding: insert into a collection with 100k records and assert the plan uses the mapping index.

#### M-02 — Project-transfer bearer secret is stored in plaintext

**Where:** `0111_project_platform.sql:12` (`secret TEXT NOT NULL`), `project/directory/transfers.rs:180-202` (insert), `:303-310` (compare), `:373-374` (expiry check).

**Impact:** The secret is a bearer credential that lets a recipient claim a project. Anyone who can read the D1 database, a backup, a Time Travel snapshot, or a log that captures bound parameters can take over a project until `expires_at_ms`. The code compares the raw stored value with `constant_time_eq`, so a digest would work equally well.

**Fix:** Store `secret_digest` (SHA-256 or an HMAC keyed by the instance secret), return the clear secret only from the create response, and compare digests in constant time. If existing rows must survive, add `secret_digest`, backfill by hashing the old value, then drop `secret` in a rebuild migration. Treat the digest like a password hash, not an encrypted value.

### High

#### M-03 — Project deletion is one synchronous cascade through the whole trigger graph

**Where:** `project/directory/write.rs:250-255` and `project.rs:501-507` now enqueue a deletion instead of deleting directly; `0111_project_platform.sql:63-75` creates `platform_project_deletions`; `project/deletions.rs:88-170` drains it. The new path is wired, but its loop is not correct.

**Impact:** The durable path is a good direction, but `advance()` has a fall-through bug. It iterates the sorted table list and executes `break 'outer` whenever a table returns fewer than `BATCH` rows (`project/deletions.rs:126-133`), including when the table is completely empty. `TABLES` is alphabetical, so a project with no `platform_account_tokens` rows (the common case) exits the loop on the first table with `deleted=0`, `used=0`; the guard at `:144` is false and the code advances to `stage='project'` and deletes the project row at `:156-170`. The project `DELETE` then cascades every remaining tenant table in one statement, which is exactly the unbounded cascade M-03 is meant to avoid. Even when the first table has rows, the same break stops the scan after the first short table, so later tables are only reached after repeated calls, and the final project delete can still see rows.

**Additional impact:** the scheduled caller (`project.rs:693`) runs `advance_pending` from `prune_sessions`, not a dedicated deletion job; a project with a stuck `stage='tenant'` row can be retried forever, and a `done` row is never pruned. The project-deletion table has no FK to `platform_projects` (intentional so the job survives the row), but completed jobs accumulate.

**Fix:** Treat `<BATCH` as “this table is drained, move to the next table”, not “stop scanning”. Track `sawRows`/`scannedAll` separately; only advance to `stage='project'` after a complete pass over every table returns zero rows. Do not delete the project row while any tenant table still has rows. Add a test with the first table empty and a later table populated, and assert the project row survives until the later table is drained. Wire `advance_pending` into its own scheduled task and prune `stage='done'` jobs after a retention window. Keep the final project delete as a last resort; it will still cascade, but it should run only against an already-empty tenant.

#### M-04 — The outbox rebuild fixes future reuse only for non-empty tables, and is a full-table rewrite

**Where:** `0004_account_preferences.sql:3-13` (original `id INTEGER PRIMARY KEY`, no `AUTOINCREMENT`), `0130_outbox_autoincrement.sql:30-125` (the fix), `realtime.rs:1261` (`SELECT max(id)`), `realtime/delivery.rs:32-35` (`WHERE id > cursor`), `workers/maintenance.rs:38-47` (delete dispatched rows after 7 days).

**Impact:** `0130` correctly changes the outbox to `id INTEGER PRIMARY KEY AUTOINCREMENT` and copies existing rows with their ids, so a non-empty outbox seeds `sqlite_sequence` to the current high-water mark. Several problems remain:

- **An already-empty outbox has no high-water to copy.** If retention already emptied the table before `0130`, the migration creates `sqlite_sequence` at `0` and the next event gets id `1`. A client whose cursor was `500` still misses that event. The migration cannot recover an id that no longer exists; it only prevents future reuse after the first post-migration insert. A one-time client reconnect after the migration is required, or the cursor must become `(created_at,id)`/timestamp-based. The same reused id also collides with `platform_webhook_deliveries`' unique `(outbox_id,webhook_id)`: a pending delivery that survived the outbox row can cause the new event's fanout to be skipped by `ON CONFLICT DO NOTHING`.
- **The migration is a full-table rewrite.** It copies the whole outbox and every dependent ledger (event log, realtime ACL, webhook deliveries, function payloads/origins/jobs) into scratch tables, deletes the live rows, drops and recreates the outbox, restores everything, and recreates 26 triggers and three indexes. On a database with millions of outbox/webhook rows this can exceed D1's 30-second statement budget and temporarily doubles the storage of those tables against the 10 GB limit. A failure rolls back cleanly, but the tenant remains unpromotable.
- **Its webhook copy is stale relative to the current `0106`.** `0130:37-40` and `:217-224` copy/restore a fixed column list that predates `claim_token` (`0106:55`). Since `0106` no longer has an outbox FK, `0130` does not need to park `platform_webhook_deliveries` at all. As written, an in-flight `sending` delivery loses its claim token on restore (it becomes the column default `''`), so the worker that owns it cannot settle it; the row later retries and may duplicate a webhook. This is also the clearest example of why the in-place edits in M-05 are dangerous: two migrations written against different snapshots no longer compose semantically.

The migration also hard-codes the final definitions of 20 triggers on other tables. That is correct for the current linear history, but it will silently revert a trigger changed by any future branch that lands before `0130` and is later merged.

**Fix:** Keep `0130` for the permanent fix, but establish a one-time cursor reset/reconnect during promotion. Seed a durable `platform_outbox_high_water` row from the greatest id still present in any outbox-dependent ledger before cleanup; if all are empty, document that old cursors are invalid and force a full realtime resync. Remove the `platform_webhook_deliveries` park/delete/restore block from `0130` because the current `0106` removes that FK; it both shrinks the migration and prevents the `claim_token` loss. Run the migration against a production-sized copy and record its duration against the 30-second migration budget; if it cannot fit, split the rebuild into a maintenance procedure or use the high-water table approach instead of a physical rebuild. Add a schema test that compares the recreated trigger SQL with the live schema after `0130`.

#### M-05 — In-place edits to already-authored migrations create unrepairable schema drift

**Where:** `0106_webhooks.sql:44-68` (the current file removes the old `outbox_id ... ON DELETE CASCADE` and adds `claim_token`/retention index), `0112_vcs.sql:90-100` (adds the `claim` column), `0111_project_platform.sql:63-75` (adds the deletion table), and the earlier edits to `0107`, `0109`, `0118` and `0104`. These files were changed while the migration set was already in the tree.

**Impact:** The current `0106` is correct: a pending webhook delivery no longer cascades from the outbox, and `platform_webhook_deliveries_retention (status, created_at_ms)` makes the prune bounded. The problem is delivery of that fix. Wrangler tracks applied migrations by filename only; it does not re-run a file whose contents changed. A database that applied the old `0106` still has the outbox FK and no `claim_token`; a database that applied the old `0112` has no `claim` column. The current Worker code binds `claim_token` and the new columns, so those databases fail at runtime even though `migrations list` says everything is applied. The same applies to `0111` (old file has no deletion table) and `0104` (new file must be applied after 0103, not renumbered into an applied slot).

**Fix:** Treat migration files as immutable once merged. Land corrections as new migrations (`0132_...` or later) that rebuild/alter the old shape; do not edit an applied filename. Add a CI check that hashes every migration file and compares it with a committed lockfile, or a `schema_migrations_checksums` table maintained by the deploy job. Before promotion, inspect the remote `d1_migrations` and the actual table SQL (`sqlite_master`) for `platform_webhook_deliveries`, `platform_vcs_state_locks` and `platform_project_deletions`; if an old shape is present, ship a repair migration rather than relying on the edited file. Add a test that runs the current Worker queries against the oldest supported applied schema.

#### M-06 — Resolved in this snapshot by `0132_cleanup_indexes.sql` and `0137`

**Where:** `0132_cleanup_indexes.sql` adds `platform_sessions_expiry`, `platform_file_tokens_expiry` (partial), `platform_session_refresh_expiry`, `platform_transactions_expiry`, `platform_usage_events_retention`, `platform_messaging_delivery_plans_retention`, `platform_compute_deployments_cleanup` and `platform_notifications_track`. `0137_worker_cron.sql` adds `platform_outbox_delivered (dispatched_at,id) WHERE dispatched_at IS NOT NULL`.

**Status:** The eight full scans documented in the prior revision are covered: the seven indexes in `0132` apply before `0134`, and `0137` covers the outbox once `0134` is fixed. The existing `platform_webhook_deliveries_retention` index was already added by `0106`. This finding is closed for the intended schema.

**Residual:** `0134` currently prevents `0137` from applying, so the outbox sweep still scans until the syntax error is fixed. Re-run `EXPLAIN QUERY PLAN` on each cleanup statement against a database that has `0134` corrected; add a plan-regression test so a future index removal is caught.

#### M-07 — Compute deployments have no index by resource

#### M-07 — Compute deployments have no index by resource

**Where:** `0038_compute_deployment_catalog.sql:12-31`; the only non-PK index is the partial branch index `WHERE status='ready' AND installation_id<>''`. Queries such as `project/compute.rs:364-366` and `workers/deletes.rs:89-107` filter by `(project_id, resource_kind, resource_id, resource_sequence)`.

**Impact:** `EXPLAIN QUERY PLAN` for `WHERE project_id=? AND resource_kind=? AND resource_id=?` uses only the PK prefix (`project_id=?`), then scans every deployment of the project. Listing deployments for one function/site, checking whether a resource has deployments, and the `ON DELETE CASCADE` from `platform_compute_resources` all become O(all deployments in the project). A project with many deployments pays this on every compute request and on every resource deletion.

**Fix:** Add a non-partial index on `(project_id, resource_kind, resource_id, resource_sequence)` (or at minimum `(project_id, resource_kind, resource_id)` plus `source_sequence` as needed). Keep the existing partial branch index for branch lookups; it serves a different query.

#### M-08 — VCS jobs are inserted but never consumed or pruned

**Where:** `0112_vcs.sql:103-127` creates `platform_vcs_jobs` with a pending index and a delivery uniqueness index; `vcs.rs:4936-4960` is the only reference under `crates/fullboard/worker/src` and only inserts `status='pending'`. There is no `SELECT`, `UPDATE`, or `DELETE` for the table in the Worker.

**Impact:** Every VCS webhook persists one job per linked resource and never processes it. The table grows without bound; on a busy repository it is the fastest route to the 10 GB database limit. The migration comment says “the scheduler or a later worker drains pending rows”, but neither exists in this tree. VCS build/installation work is silently lost even though the API accepted the webhook.

**Fix:** Either add the bounded worker/scheduler that claims `pending` rows and records terminal state plus a prune for `done`/`failed`, or remove the table and reject the feature until a consumer exists. At minimum add a scheduled `DELETE` for terminal rows older than a retention window and a metric/alarm on the pending count.

#### M-09 — Global unique IDs block valid same-named resources in other tenants

**Where:** `0033_project_keys.sql:7` (`UNIQUE INDEX platform_project_keys_ids ON platform_project_keys (id) WHERE id IS NOT NULL`), `0034_project_platforms.sql:4` (`id TEXT UNIQUE`), code `project/keys.rs:226-232` (user-supplied `keyId`), `project/platforms.rs:274-278` (user-supplied `platformId`) and `:332-333` (`ON CONFLICT(id)`).

**Impact:** Appwrite key IDs and platform IDs are project-scoped resources with user-supplied IDs. A user can create key `mobile` in project A and the same `mobile` in project B in the reference; here the second insert conflicts globally. The API then returns “already exists” for an ID that does not exist in that project, which is both a functional regression and a cross-tenant existence oracle. The `0034` backfill can also abort if two imported projects contain the same platform ID.

**Fix:** Make both constraints project-scoped: `UNIQUE (project_id, id)` / `CREATE UNIQUE INDEX ... ON (project_id, id) WHERE id IS NOT NULL`. Change the conflict targets to `(project_id, id)`. Add a migration that first checks for duplicate `(project_id,id)` values (there should be none) before rebuilding the indexes.

#### M-10 — `0131` fixes relation integrity but silently drops orphan edges

**Where:** original `0093_record_relations.sql:1-16` (no `STRICT`, no FKs); fix `0131_relation_integrity.sql:17-90`; the `WHERE EXISTS` filter at `:43-75` drops any edge whose project, collection or record is missing.

**Impact:** The tenant/record FKs and cascades are a real improvement and close the project-deletion leak described in earlier revisions of this audit. The migration is not lossless, however: every pre-existing edge that fails one of the five `EXISTS` checks is silently discarded, with no count, no quarantine table and no way to distinguish an intentional stale edge from a relation whose record was written before the edge (an ordering the old schema allowed). On a production migration this can be a silent data loss that is only noticed when a many-to-many UI loses links.

**Fix:** Insert rejected rows into a `platform_record_relations_orphans` table (or write a count to the migration log) before dropping them, and fail the migration if the orphan count exceeds an expected threshold. Add a pre-flight query that classifies each rejection reason. If relation writers can legitimately insert before records, fix the write order first, then run the rebuild. The `STRICT`/FK/cascade part is correct; only the silent deletion needs to become observable.

### Medium

| ID | Finding | Where | Impact | Fix |
|---|---|---|---|---|
| M-11 | `jwt_session_owners` grows forever | `0019_session_jwt_ownership.sql:1-5`; `workers/deletes.rs:32-45` deletes sessions only | One row per session ever created; unbounded on the 10 GB database. Retaining ownership is security-relevant, but forever is not required once the JWT lifetime has passed | Add `expires_at_ms` (or `observed_at_ms`) and prune after the maximum JWT lifetime; keep `ambiguous` rows longer if needed |
| M-12 | Compute-variable FK uses a generated column with no matching index | `0049_project_variables.sql:5,25-26,41-42`; index is on `resource_kind`, FK is on `compute_kind` | Resource deletion scans all project variables; `EXPLAIN` only uses the project prefix | Add `(project_id, compute_kind, resource_id, resource_sequence)` or change the FK to a non-generated `resource_kind` with a partial `WHERE resource_kind<>'project'` design |
| M-13 | Review FKs are indexed by sequence, not by the FK id | `0109_reviews.sql:131,136-137,168,173-174` | Deleting a review scans all findings/events in the project to resolve the FK | Add `(project_id, review_id)` indexes; keep sequence indexes for ordering |
| M-14 | Missing FK support indexes on several tables | `0039_static_site_assets.sql:31-38` (asset_set), `0012_schema_jobs.sql:14-18` (collection), `0063_oauth2_login_proofs` (identity), `0072_messaging_push_ledger.sql:53-75` (ledger_id), `0013_storage.sql:11-27` (bucket_generation), `0038` (worker bundle resource) | Cascades scan the child table by project prefix; noticeable at scale, invisible in small tests | Add the corresponding child-key indexes; verify plans for each cascade |
| M-15 | VCS PKCE/state locks have no TTL | `0112_vcs.sql:79-100`; `vcs.rs:1355-1377` deletes PKCE only on a successful callback, `:1849-1861` inserts state locks with no delete | Abandoned authorization flows and every consumed state remain forever | Add `expires_at_ms`/retention and a scheduled prune; seal or hash the PKCE verifier if it is kept longer than one exchange |
| M-16 | Expired project transfers are never pruned | `0111_project_platform.sql:4-22`; `project/directory/transfers.rs` deletes only on claim or explicit delete | Rows survive indefinitely after expiry; small but unbounded | Add a bounded scheduled delete by `expires_at_ms`, and an index on it |
| M-17 | Probe signals and usage gauges have no retention | `0118_alerts.sql:225-237` (`platform_monitor_probe_signals`), `0110_notifications_usage.sql:75-87` (`platform_usage_gauges`), writer `workers/stats.rs:98-107` | Probe readings per monitor per check and gauge points per change accumulate forever; the 10 GB limit is reached by time alone | Prune probe signals before the monitor's window needs them; compact gauges to one point per bucket or apply a per-project retention window |
| M-18 | Four read-only tables have no producer in this Worker | `0110_notifications_usage.sql:12-59` (`platform_notifications`), `:61-73` (`platform_usage_events`), `0118_alerts.sql:208-219` (`platform_monitor_usage_metrics`), `:225-237` (`platform_monitor_probe_signals`); readers `notifications.rs`, `usage.rs:1040`, `alerts.rs:1980,2082` | The API can read empty series forever; the alert evaluator has no readings, so usage/probe monitors never fire. Retention cannot be assigned to a producer that does not exist | Either land the producer and its bounded retention, or mark these endpoints/features unsupported until they have one |
| M-19 | Migration history has no retention | `0108_migrations.sql:1-28`; `migrations/jobs.rs:269` deletes only on explicit delete | One row per migration job, including full `response` JSON, forever | Add a retention window for terminal jobs and a bounded prune; keep failures longer if audit requires |
| M-20 | Scratch batch tables only clean up on the success path | `0075_record_create_batches.sql`, `0077_record_mutation_batches.sql`, `0098_record_delete_plan.sql`; inline deletes in `records/writes/bulk.rs:563`, `records/writes/mutations.rs:381`, `records/writes/cascade.rs:264-276` | A Worker crash between staging and cleanup leaves rows with no timestamp, so no sweep can find them; tokens/scopes are random so rows accumulate | Add `created_at_ms` and a scheduled bounded delete by age; or use a per-invocation temporary mechanism |
| M-22 | `platform_user_prefs_updated` and `platform_user_registered` can insert NULL `created_at` | `0004_account_preferences.sql:17-30`, `0017_identity.sql:42-57`; `platform_outbox.created_at` is `NOT NULL` (`0004:11`) | A legacy/imported user without `$updatedAt`/`$createdAt` in `account_profile` causes the prefs update or user creation to abort in the trigger | Use `coalesce(json_extract(...), strftime(...))` or a stored timestamp column |
| M-23 | Disabling a user no longer clears account tokens | `0028_blocked_account_tokens.sql:3-8` intentionally drops the `enabled` branch from `0027_account_tokens.sql:41-46` | Password-reset/login tokens for a disabled user survive until expiry. Use paths check `enabled=1`, so this is defense-in-depth rather than immediate account takeover | Restore an `enabled=0` branch, or document why disabled-user tokens must remain; add a test on the disable path |
| M-24 | Target sequence ordering has no uniqueness guarantee | `0101_target_sequences.sql:1-18`; the order index is non-unique (`:20-21`) | Concurrent/retried target inserts can share a `sequence`; message recipient order becomes non-deterministic | Add `UNIQUE (project_id, sequence)` if the reference guarantees it, and handle the migration's `INSERT OR IGNORE` duplicates first |
| M-25 | Webhook sequence is non-unique | `0106_webhooks.sql:23,42`; creation uses `max(sequence)+1` at `webhooks.rs:500-507` | Two webhooks can share a sequence under concurrency; list ordering ties | Add `UNIQUE (project_id, sequence)` and retry on conflict |
| M-26 | Video/rendition/profile and schedule resource references lack FKs | `0107_videos.sql:53-80` (`profile_id`), `0111_project_platform.sql:24-39` (`schedules.resource_id`), `0107_videos.sql:19-48` (`bucket_id`/`file_id`) | Deleting a profile/resource/file leaves rows pointing at missing IDs; API views can return dangling references | Add composite FKs where the parent key is stable; otherwise add explicit cleanup in the resource-delete path |
| M-27 | Client registration writes recompute the project host list | `0034_project_platforms.sql:15-65`, view `platform_registered_hosts` and three triggers | Every platform create/update/delete scans up to 1,000 registrations and rewrites `platform_projects.platform_hosts` JSON, serializing writes for that project | Compute the host list on read, or maintain it in a small normal table with an indexed lookup instead of a JSON aggregate trigger |
| M-28 | Session-limit and target-cleanup triggers rewrite user JSON on login | `0030_auth_devices.sql:43-60`, `0067_messaging_target_sessions.sql:47-70` | A login can delete sessions and rewrite `account_profile.targets` for the user; churn multiplies JSON scans and writes | Move max-session eviction and target cleanup to a bounded worker after session creation; keep the trigger only for correctness-critical deletes |
| M-29 | Deployment-detach trigger scans proxy rules per deployment | `0047_deployment_mutations.sql:4-42`; JSON predicates at `:10-20` | Deleting a function/site with D deployments scans all project proxy rules D times and updates the resource each time; project deletion multiplies it | Promote the deployment identifiers to indexed columns, or delete the dependent rules once per resource instead of per deployment |
| M-30 | Video cascades emit an outbox event per child row | `0107_videos.sql:184-252` | Deleting one video emits delete events for the video, each rendition and each caption; each event fans out to webhooks and realtime ACL | Suppress outbox emission when the parent is being cascade-deleted, or batch the event with a parent identifier; keep individual events for explicit child deletes |
| M-31 | Storage cleanup updates the bucket once per file | `0013_storage.sql:74-84` | Deleting a bucket/project with N files performs N `UPDATE`s of the same bucket row and N `storage_gc` inserts | Recompute the bucket total once in the delete path; queue objects in a batched statement |
| M-32 | Identity-email ownership has no reverse index and retains conflict PII | `0104_identity_email_ownership.sql:6-32`; owner FK to `platform_users` but PK is `(project_id,email)`; `platform_identity_email_conflicts` has no cleanup | Deleting a user scans the owner table to find its rows; the conflict table keeps plaintext emails indefinitely after the operator resolves them | Add `(project_id,user_id)` on `platform_identity_email_owners`; prune or anonymize conflict rows after review; add project FK/cascade if conflict history is not required |

M-21 from an earlier revision (non-`STRICT` `platform_record_relations`) is closed by `0131`; the live table is now `STRICT` with tenant FKs.

### Low

| ID | Finding | Where | Impact / Fix |
|---|---|---|---|
| L-01 | Replay is not idempotent outside Wrangler | `0026`, `0027`, `0029`, `0049` rename/drop/recreate; seed `INSERT`s in `0001`, `0018`, `0019`, `0034`, `0048`, `0057` | Expected under `d1_migrations`, but a custom re-apply/splitter will fail or lose data. Always use `wrangler d1 migrations apply`; add a test that rejects a changed filename for an applied migration |
| L-02 | Numbering gaps and stale docs | `0102`, `0113`, `0115`–`0117`, `0135`, `0120`–`0129`; duplicate `0132`; `docs/deployment.md` says 112/7 incl `0103` | Harmless for Wrangler because it tracks names, but the duplicate `0132` makes ordering ambiguous. Do not renumber applied files; add a lockfile and confirm remote `d1_migrations` |
| L-03 | FTS shadow storage | All 13 FTS5 tables; 64 shadow tables | Duplicates indexed text on top of the source rows. Fine for small tenants; include in the 10 GB budget and monitor `platform_*_search*` growth |
| L-04 | Global random object keys are not tenant-prefixed | `0013_storage.sql:11-20`; `storage/files/upload.rs:239` (`fullboard/files/{random}`) | Random keys avoid collisions and authorization always checks `project_id`, but an operator cannot tell the tenant from the object key; a leaked key is a bearer locator. Prefix with the project ID if operations need tenant attribution |
| L-05 | `platform_event_log` has no cascade | `0005_event_delivery.sql:1-4` | Maintenance deletes it before the outbox, and the FK is `NO ACTION`. Any future outbox delete path must repeat the order. Add `ON DELETE CASCADE` in a rebuild or document the ordering |
| L-06 | OIDC JWKS cache entries are never pruned | `0060_oidc_native.sql:1-7` | Cache keyed by URL; stale provider URLs survive project deletion. Small; add a TTL/prune when touching the OIDC task |
| L-07 | Sequence trigger inserts omit column lists | `0109_reviews.sql:265-380`, `0118_alerts.sql:115-140`, `0021_teams.sql:44-52` | `INSERT INTO ... VALUES` depends on column order. Add explicit column lists so a later `ALTER` cannot silently reorder |
| L-08 | Outbox payload and migration response share the 2 MB row limit | `0004:10`, `0108:18`, `0106:44` | A near-limit document duplicated into the outbox/webhook delivery can exceed D1's 2,000,000-byte row limit. Validate the document size against the remaining budget or store a reference |
| L-09 | `platform_record_relations` and scratch tables use `IF NOT EXISTS` while peers do not | `0093:1,15`; `0098:5,16`; `0131:17` | Inconsistent idempotency. Harmless under a ledger, but it hides a wrong pre-existing schema instead of failing |

## 5. D1 compatibility and platform assumptions

The migrations use only features D1 documents as supported. The risks are limits and behavior, not syntax:

| Assumption | Status | Action |
|---|---|---|
| `STRICT` tables | Supported; all 151 application tables use it after `0138` | Keep it |
| FTS5 (`fts5`, `unicode61 remove_diacritics 2`) | Supported by D1 | Safe after `0132_record_search_index.sql`; test the external-content mapping under load |
| JSON functions (`json_valid`, `json_type`, `json_extract`, `json_each`, `json_group_array`) | Supported | Fine; note `json_group_array` order is not guaranteed |
| Partial and expression indexes | Supported; all expressions here are deterministic (`lower`, `json_extract`, `length`) | Fine. Verify `platform_sessions_provider_subject` and `platform_compute_branch_deployments` on a remote staging DB |
| `GENERATED ALWAYS ... VIRTUAL` | Supported by SQLite/D1 | Fine, but the generated-column FK in M-12 needs its own index |
| `ALTER TABLE ... RENAME` rebuilds | Supported; 865/867 statements pass with FKs on; the two `0134` triggers fail on `RAISE` syntax, not on ALTER | Fine for these files; future rebuilds that introduce FKs over orphan data need `PRAGMA defer_foreign_keys=ON` or a data cleanup |
| `unixepoch('subsec')` | Requires SQLite ≥ 3.42; 15 uses in 9 files; local SQLite 3.45.1 | The repository does not pin the D1 SQLite version. Verify on the target D1 before promotion; if unavailable, replace with `CAST(strftime('%s','now') AS INTEGER)*1000` |
| `WITH ... MATERIALIZED`, window functions, `ON CONFLICT ... WHERE` | Supported by modern SQLite | Fine |
| `CREATE TABLE ... AS SELECT` (0130 scratch tables) | SQLite core; not called out in the D1 SQL-statements page | Verify on a remote staging database; if D1 rejects it, replace the seven scratch copies with explicit `CREATE TABLE` + `INSERT ... SELECT` |
| `PRAGMA`, `VACUUM`, `ATTACH`, savepoints | Not used | Fine |
| 100 KB SQL statement limit | Largest statement 3,419 bytes | Fine |
| 100 columns per table | Maximum 43 | Fine |
| 2 MB row limit | Documents, outbox payloads and webhook deliveries are duplicated | Validate near-limit documents; see L-08 |
| 10 GB per database, single platform database for all tenants | Architectural limit | The unbounded tables in §7 make this reachable. Either archive old tenants or split per-tenant databases; D1 itself recommends smaller per-tenant databases |
| 30 s per query, one database single-threaded | Trigger cascades and the `0130`/`0134` rewrites can exceed it | M-00/M-03/M-04 are the concrete failures; no migration can fix the single-threaded property |

## 6. Tenant isolation

**What is correct:**

- Every project-scoped application table either starts its primary key with `project_id` or has a leading `project_id` index. Tenant list/lookup paths use that prefix.
- Composite foreign keys generally include `project_id` on both sides, which prevents cross-project references even when IDs collide (sessions, memberships, data records, collections, deployments, messaging, transactions, reviews, videos, webhooks).
- Unique constraints are project-scoped for users (email/phone), sessions, memberships, collections, records, deployments, messaging, reviews, videos, webhooks and migration jobs.
- Proxy domains and hostnames are intentionally global; a domain cannot be claimed by two projects. `platform_jwt_session_owners.session_id` is intentionally global to detect cross-project token reuse.

**What is wrong or risky:**

1. **Two user-supplied IDs are globally unique (M-09):** project keys and client platforms. Fix to `(project_id,id)`.
2. **`platform_record_relations` tenant integrity is fixed by `0131`:** project/collection/record FKs now cascade, and the table is `STRICT`. The remaining issue is the migration's silent drop of pre-existing orphan edges (M-10), not the live schema.
3. **Project-scoped tables without a `project_id` FK:** `platform_outbox` (blanks on project delete), `platform_proxy_hostnames` (must survive for remote deletion), `platform_jwt_session_owners` (security ledger), `platform_record_delete_plan` (scratch), `platform_function_input_gc` (GC), `platform_compute_build_objects` (GC). The last two have no project cleanup; they rely on GC and can outlive the project briefly. Document each exception in the table's comment.
4. **Two installation sources of truth:** `platform_review_installations` (`0109:13-28`) and `platform_vcs_installations` (`0112:10-33`). The current `0109` comment says the API mirrors VCS-only installations and writes `reviewNewRepositories` to both. There is no FK or reconciliation job. If a write to one succeeds and the other fails, reviews and VCS disagree. Add an explicit reconciliation task or collapse to one table with a compatibility view.
5. **Global object keys are not tenant-scoped (L-04).** Authorization is correct, but operational attribution and leak blast radius are worse than a prefixed key.
6. **Identity-email ownership is now enforced by `0104`**, but `platform_identity_email_conflicts` stores plaintext emails without a project FK or cleanup (M-32), and `platform_identity_email_owners` has no `(project_id,user_id)` index for the user-delete cascade.

## 7. Retention and cleanup

`workers/**` and the module sweeps cover more than the obvious tables, but the following are unbounded or rely on an inline cleanup that can be skipped:

| Table | Producer | Sweep | Status |
|---|---|---|---|
| `platform_outbox` | every audited mutation/trigger | `workers/maintenance.rs:34-55`, 7 days after `dispatched_at` | `0137` adds the delivered index but is blocked by `0134`; undispatched rows are never aged out (M-04) |
| `platform_event_log` | queue consumer | deleted with outbox | Bounded by outbox |
| `platform_sessions` | auth | `workers/deletes.rs:32-45` | Swept; `0132` expiry index |
| `platform_file_tokens` | storage tokens | `workers/deletes.rs:47-61` | Swept; `0132` partial expiry index |
| `platform_session_refresh` | OAuth refresh | `workers/maintenance.rs:59-72` | Swept; `0132` expiry index |
| `platform_transactions` | transactions API | `workers/database.rs:27-40` | Swept; `0132` expiry index |
| `platform_list_cache` | list reads | `records.rs` prune | Swept, indexed by `expires_at_ms` |
| `platform_record_operator_runs` | filtered operators | `records.rs` prune | Swept, indexed by `expires_at_ms` |
| `platform_presences` | realtime | `presences.rs` prune | Swept, indexed |
| `platform_auth_attempts`, `platform_auth_devices`, `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_tokens`, OAuth2 flows/proofs | auth | `events.rs` + module sweeps | Swept, indexed |
| `platform_account_tokens` | email/recovery | `account/email_tokens` maintain | Swept, indexed |
| `platform_messaging_delivery_plans` | messaging | `workers/maintenance.rs:80-97` | Swept 7 days after terminal message |
| `platform_messaging_push_ledger` | MQTT/push | `messaging/dispatch/mqtt.rs:259-269` | Swept 7 days; publications cascade |
| `platform_mqtt_connections/rates/cursors` | MQTT | `mqtt/auth.rs:136-143` | Swept, indexed |
| `platform_site_logs`, `platform_function_executions` | delivery/runtime | module prune | Swept, indexed |
| `platform_webhook_deliveries` | outbox trigger | `webhooks/delivery.rs:220-252` | 7-day terminal / 30-day pending; current `0106` has no outbox FK and a `(status,created_at_ms)` index. `0130` still parks/restores it without `claim_token` (M-04) |
| `platform_usage_events` | no producer in this Worker | `workers/maintenance.rs:102-116` | Swept 180 days; `0132` time index |
| `platform_storage_gc`, `platform_storage_upload_gc`, `platform_compute_build_objects` | storage/compute | `storage/gc.rs`, `compute_builds/objects.rs` | Swept |
| `platform_jwt_session_owners` | session trigger | none | **Unbounded**, one row per session ever (M-11) |
| `platform_vcs_jobs` | VCS webhooks | none | **Unbounded**, never read (M-08) |
| `platform_vcs_pkce`, `platform_vcs_state_locks` | VCS OAuth | only PKCE delete on callback | **Unbounded** abandoned rows (M-15) |
| `platform_monitor_probe_signals` | external probe runner (none in tree) | none | **Unbounded** if written (M-17) |
| `platform_usage_gauges` | `workers/stats.rs:98-107` | none | **Unbounded** on value change (M-17) |
| `platform_notifications` | none in tree | none | **Unbounded** if imported/written (M-18) |
| `platform_monitor_usage_metrics` | none in tree | none | **Unbounded** if a writer lands (M-18) |
| `platform_migrations` | migrations API | none | History grows (M-19) |
| `platform_project_transfers` | console transfers | claim/delete only | Expired rows remain (M-16) |
| `platform_identity_email_conflicts` | `0104` conflict scan | none | Plaintext conflict emails persist forever; no PK/FK/project cascade |
| `platform_project_deletions` | `project/deletions.rs` (called by delete route/scheduler) | none | Completed jobs are never pruned; table has no project FK by design; loop bug in M-03 |
| `platform_review_events/findings/usage/learnings` | reviews | none | Review history grows; missing review FK indexes (M-13) |
| `platform_record_batch`, `platform_record_delete_plan` | record writes/deletes | inline only | Crash leftovers have no timestamp (M-20) |
| `platform_record_relations` | relation writes | project/collection/record cascade after `0131` | Bounded by its parents; the `0131` migration drops old orphans (M-10) |
| `platform_record_import_parts` | importer (none in tree) | cascade only | No producer; no retention |
| `platform_function_event_payloads` | function events | `event_dispatch.rs:132-145` | Bounded while jobs make progress; a stuck job retains payload and blocks outbox cleanup via `RESTRICT` |
| `platform_oidc_jwks` | OIDC | none | Stale URL entries (L-06) |

## 8. Top 10 risks

| # | Risk | Severity | Evidence | First fix |
|---:|---|---|---|---|
| 1 | `0134` does not compile, so the migration set stops before `0136`–`0138` | Critical | M-00 (`0134:19,32`) | Constant `RAISE` message; CI applies the full set |
| 2 | Project deletion falls back to the unbounded cascade because the deletion worker stops at the first short/empty table | High | M-03 (`project/deletions.rs:126-170`, `0111:63-75`, `0038:52-56`, `0103:84-90`) | Fix the scan loop; delete only after every tenant table is drained |
| 3 | `0130` fixes future outbox id reuse but cannot recover an already-deleted high-water, copies every ledger, and its stale webhook scratch list loses `claim_token` on restore | High | M-04 (`0004:4`, `0130:30-125`, `0106:55`, `realtime/delivery.rs:32-35`) | Seed a durable high-water, force one cursor reset, remove the webhook copy, size-test the rebuild |
| 4 | In-place edits to already-authored migrations cannot reach a database that applied the old file, while the Worker now expects the new columns/constraints | High | M-05 (`0106:44-68`, `0112:90-100`, `0111:63-75`, `0104`) | Freeze applied files, ship repairs as new migrations, lock file hashes in CI |
| 5 | Deployments have no resource index; listing/deleting one resource scans all project deployments | High | M-07 (`0038:12-31`) | `(project_id, resource_kind, resource_id, resource_sequence)` |
| 6 | VCS jobs are persisted but never consumed or pruned | High | M-08 (`0112:103-127`, `vcs.rs:4936-4960`) | Add the worker/prune or remove the feature |
| 7 | Project-transfer secret is plaintext | Critical | M-02 (`0111:12`, `transfers.rs:180-202`) | Store a digest, return the secret once |
| 8 | Global unique key/platform IDs block the same ID in another project | High | M-09 (`0033:7`, `0034:4`, `keys.rs:226-232`, `platforms.rs:274-278`) | Composite `(project_id,id)` uniqueness |
| 9 | `0131` silently drops pre-existing relation edges that fail its new FKs | Medium | M-10 (`0131:43-75`) | Quarantine/count orphans before dropping them |
| 10 | One 10 GB D1 database holds every tenant, while `platform_jwt_session_owners`, usage gauges, probe signals, notifications and migration history have no retention | High | §1, §5, §7 | Add retention/archiving and a per-tenant capacity alarm; split tenants before the limit |

Also on the watch list: `0131` silently drops pre-existing relation edges that fail its new FKs (M-10), so the migration needs a quarantine/count before it runs against production data.

## 9. Migrations that look safe

“Safe” here means **no Critical or High finding** in this audit. Several listed files still have a Medium/Low caveat in §4 (for example `0030`, `0039`, `0063`, `0067`, `0072`, `0075`, `0101`) and must be read with that caveat. Every file still inherits the platform-wide risks (single 10 GB D1 database, trigger write amplification, raw replay is not supported) and any later migration that alters its tables.

```
0001, 0003, 0005–0008, 0014, 0016, 0018, 0022–0024,
0029–0032, 0035–0037, 0039–0046, 0050–0056, 0058,
0059, 0060, 0062, 0063, 0064–0069, 0071–0076,
0080–0086, 0087, 0088–0090, 0092, 0094–0097,
0099–0101, 0105, 0114, 0119, 0131
```

Notes on that list:

- `0035`–`0037` intentionally use global domain/hostname uniqueness; that is a tenant-isolation feature, not a bug.
- `0046` is safe because deleting a function cascades `platform_function_schedules`; it is the separate `platform_schedules` table in `0111` that lacks an FK.
- `0051` and `0054` are listed as safe; their build/intent rows rely on the GC task rather than an FK, which is intentional but worth monitoring.
- `0063` is safe from the Critical/High review; its missing identity lookup index is M-14.
- `0074`/`0076` only redefine the realtime ACL trigger; the final definition is the one in `0097`.
- `0119` is bounded (one row per scheduled task name).
- `0131` is safe from the Critical/High review but has the silent orphan-edge deletion in M-10; quarantine/count before running it on real data.

**Files with a Critical/High schema finding:** `0004`, `0009`, `0013`, `0033`, `0034`, `0038`, `0047`, `0057`, `0107`, `0111`, `0112`, `0130`, `0134`. `0102`, `0113`, `0115`–`0117`, `0120`–`0129` and `0135` are gaps; two files share `0132`. Medium/Low-only files are intentionally not in this blocking list; their defects are still in §4 and §7.

**Files edited in place after authoring:** `0104`, `0106`, `0107`, `0109`, `0111`, `0112`, `0118` (M-05 process risk). These are not counted as schema defects, but a database that applied an earlier revision will not receive the current DDL through Wrangler.

## 10. Verification limits

- The replay proves SQLite syntax, ordering, FK targets and trigger creation. It does not prove D1 remote behavior, D1's current SQLite version, or Miniflare parity.
- The local D1 state is at 99 applied migrations, so no route using `0100`–`0138` was exercised here. Production must apply the full set before serving traffic; `0130` additionally needs a production-sized duration test because it rewrites the outbox and its ledgers, and `0134` must compile first.
- The Worker and migration trees are under active edit. `0104`, `0106`, `0107`, `0109`, `0111`, `0112`, `0118` and the late `0130`–`0138` files changed during this audit; the findings use the 23:09 snapshot. Re-run the parse after any migration edit, especially for line numbers, the in-place migration drift in M-05, and the transient `platform_vcs_pkce` issue noted in §3.
- No remote credentials, Cloudflare account, or network were used. No migration, Rust, configuration, RFC, or existing document was modified.