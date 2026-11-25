# D1 migration lint — `crates/fullboard/worker/migrations`

Read-only audit, re-snapshotted 2026-11-25T00:24Z. No migration, Rust source, configuration, RFC, or existing document was changed.

| | |
|---|---|
| Scope | All SQL under `crates/fullboard/worker/migrations/`; cross-checks against `crates/fullboard/worker/src/**` |
| Migration snapshot | 2026-11-25T00:32Z, **130 files**, aggregate SHA-256 of the sorted per-file hashes `ca1e002cee10104b79cd2632651d15150eea08e9d242afe84c98762b1fce0d05` |
| Repository snapshot | HEAD `2c30e55b20` plus the working tree |
| Verification | Every file applied in order with `node:sqlite` and `PRAGMA foreign_keys=ON`: **130/130 apply**, 0 statement errors. Schema read back from `sqlite_master`: 153 application tables (all `STRICT`), 13 FTS5 virtual tables, 65 shadow tables, 22 views, 182 triggers, 224 explicit indexes, 232 `sqlite_master` tables including `sqlite_sequence` |
| Not re-run | The static "prepare every Rust SQL literal" sweep of the previous revision; remote D1/Miniflare apply; any write. The local `.wrangler` D1 database is still at `0099_list_cache.sql` (99 applied), not at this snapshot |
| Audience | Migration author / on-call operator. Line numbers are a snapshot; prefer the cited object name when a file moves |

## 0. Verdict

The set now **compiles and replays cleanly**: the two defects that stopped the previous snapshot are gone, and the findings that were waiting on a repair migration (M-07, M-09) now have one. What remains is operational risk, not a blocking DDL error:

1. **`0134_relation_validation.sql` compiles.** The two triggers use a constant `RAISE(ABORT, 'relationship_value_invalid')`; all 130 files apply in order. `0136`–`0142` are reachable.
2. **Project deletion still ends in a cascade.** The deletion worker stops at the first short/empty tenant table and then deletes the project row, whose FKs cascade every remaining row on a single-threaded 10 GB D1 database (M-03).
3. **`0130` fixes future outbox id reuse only for non-empty tables, and is a full-table rewrite.** Its webhook scratch list still predates `claim_token` (M-04).
4. **In-place edits to applied files remain a delivery problem.** `0139`–`0142` show the correct pattern — repairs as new migrations — but a database that applied the old `0104`/`0106`/`0111`/`0112` does not receive the current DDL through Wrangler (M-05).
5. **The old Critical/High findings are closed:** plaintext transfer secret (M-02), global unique key/platform ids (M-09), compute deployment index (M-07), cleanup indexes (M-06), record search (M-01), VCS job consumption/pruning (M-08, with a residual), VCS PKCE/state TTL (M-15), transfer and migration retention (M-16/M-19).

## 1. Inventory

| Object | Count | Notes |
|---|---:|---|
| Migration files | 130 | `0001`–`0142`; three files share `0141`; gaps in §2 |
| Application tables | 153 | All 153 `STRICT` |
| FTS5 virtual tables | 13 | `platform_*_search` |
| FTS5 shadow tables | 65 | 12 tables × 5; `platform_record_search` is external-content and has `_index` instead of `_content` |
| `sqlite_sequence` | 1 | Outbox autoincrement ledger |
| Total `sqlite_master` tables | 232 | 153 + 13 + 65 + 1 |
| Views | 22 | |
| Explicit indexes | 224 | Does not count implicit PK/UNIQUE autoindexes |
| Triggers | 182 | All 182 created |
| Largest SQL statement | 3,419 bytes | `0118_alerts.sql`; far below D1's 100 KB limit |
| Largest column count | 43 | `platform_monitors`; below D1's 100-column limit |

Trigger density is high: `platform_users` has 21 triggers, `platform_proxy_rules` 9, `platform_data_records` 8, `platform_compute_resources` 8, `platform_projects` 8, `platform_storage_files` 6, `platform_outbox` 6, `platform_messaging_messages` 6, `platform_compute_deployments` 6, `platform_teams`/`platform_sessions`/`platform_legacy_identity_emails`/`platform_identities` 5 each. On a single-threaded D1 database, every additional trigger is on the critical path of every write.

## 2. Numbering, naming and collisions

- **Duplicates:** `0141` is used three times (`0141_jobs_events.sql`, `0141_project_metadata_secrets.sql`, `0141_retention.sql`). Wrangler tracks filenames, so both apply in lexicographic order, but the number is ambiguous for humans and for any tool that keys on it. Every other number from `0001` to `0142` is used at most once.
- **Gaps:** `0102`, `0115`, `0116`, `0117`, and the whole `0120`–`0129` block. `0113` and `0135` **exist** (`0113_s3.sql`, `0135_cleanup_indexes.sql`); earlier revisions listed them as gaps and listed `0132` twice — those were snapshot errors. `git log --diff-filter=D -- 'crates/fullboard/worker/migrations/*.sql'` returns no deleted file, so these are authoring gaps, not removed history. Wrangler tracks applied files by filename; do not renumber an applied file.
- **Documentation drift:** `docs/deployment.md` still describes an earlier count. The current tree has 130 files; the gaps are the five numbers above plus `0120`–`0129`.
- **Stale local state:** the local `.wrangler` D1 database has 99 applied migrations, newest `0099_list_cache.sql`; 31 current files are not applied locally. Routes using later tables fail until the schema is applied. `docs/deployment.md` already describes this class of drift.
- **Current collisions:** none. The final schema has no duplicate table, view, index, or trigger name; no trigger points at a missing relation.
- **Redefinitions:** many object names are defined more than once. All are intentional replacements preceded by `DROP`/`DROP VIEW` or by a table rebuild: `0025`→`0026`→`0027` email/account tokens, `0028` contact trigger, `0030` session trigger, `0036`/`0037` proxy hostname objects, `0046`/`0051` function-job triggers, `0048`/`0049` compute variables, `0066`/`0067`/`0101` messaging targets view, `0069`/`0100` messaging triggers, `0074`/`0076`/`0097` realtime ACL trigger, the 26 outbox-writing triggers plus three outbox indexes in `0130`, the six record-search triggers replaced by `0132_record_search_index.sql`, the `0104` identity owner guards, and the `0139` rebuild of `platform_client_registrations` (drops three triggers and the `platform_registered_hosts` view, then recreates them unchanged). This is safe when applied once in order, but fragile under any replay mechanism that re-executes files or statements without the Wrangler ledger.

## 3. Migration ordering and Rust usage

- **No forward table references.** Every table/view referenced by a migration is created earlier in the same or an earlier file. All 130 files apply in order with foreign keys on.
- **Repairs ship as new migrations.** `0139_project_scoped_ids.sql` replaces the global unique indexes on project keys and client registrations with `(project_id,id)`; `0140_compute_deployment_lookup.sql` adds `platform_compute_deployments_by_resource`; `0142_sql_hot_path_indexes.sql` adds the remaining hot-list and FK-support indexes; `0141_retention.sql` adds the retention access paths; `0141_jobs_events.sql` adds the durable jobs-service inbox. None edits an applied file, which is the pattern M-05 asks for.
- **A transient parse defect in `0141_project_metadata_secrets.sql` is fixed.** Its `INSERT … SELECT … FROM platform_project_plaintext_secrets ON CONFLICT` was first written without a `WHERE` guard; SQLite parsed `ON` as a join clause and rejected the file (`near "DO": syntax error`). The current file adds the guard and applies. This is exactly the class of defect the full-set replay gate is for.
- **Late fixes landed during earlier audits.** `0104_identity_email_ownership.sql` adds the identity-email owner guard, `0106_webhooks.sql` detaches deliveries from the outbox, `0111_project_platform.sql` adds the project-deletion job table, and `0112_vcs.sql` adds the VCS lock claim and expiry. `0130`/`0131` rebuild the outbox and relations. `0132`–`0138` add the record-search mapping, upload envelope, worker cron and schedules. These are evaluated below rather than assumed correct because they target known bugs.
- **A fix that is wired but still falls back to the cascade.** `0111_project_platform.sql` creates `platform_project_deletions`; `project/deletions.rs` implements `enqueue`/`advance`/`advance_pending`, and the project delete route and scheduler call them. The `advance()` loop breaks on the first table with fewer than `BATCH` rows, including an empty table, so it can advance to `stage='project'` and trigger the old cascade before draining the tenant (M-03). The migration alone does not fix project deletion.
- **`platform_video_profiles` moved between migrations.** `0107_videos.sql` creates renditions with `profile_id` but the profile table is created later in `0111_project_platform.sql`. There is no FK, so this applies. It is a logical/module-boundary smell: a future FK cannot be added in `0107`, and the video schema is split across two unrelated migrations.
- **Producers landed for two of the four read-only tables.** `platform_notifications` is materialised by `notifications/producer.rs` from `platform_outbox` and `platform_monitor_alerts`, drained lazily from the notification list route and bounded by a cursor. `platform_monitor_probe_signals` is written by `alerts/evaluate.rs` when the evaluator runs, but the evaluator is not called from the Cron matrix. `platform_usage_events` and `platform_monitor_usage_metrics` still have no writer in this Worker; the migration crate's `usage-sql`/`alerts-sql` importers do not give it one.

## 4. Findings

Severity is about the self-hosted/production impact of the schema and the code paths that use it, not about whether the DDL is syntactically valid.

### Critical

None open at this snapshot.

#### M-00 — Closed: `0134_relation_validation.sql` compiles

**Was:** `RAISE(ABORT, 'literal:' || NEW.id)` is rejected by SQLite (`near "||": syntax error`); the set stopped at `0134` and `0136`–`0138` never applied.

**Now:** both triggers use `SELECT RAISE(ABORT, 'relationship_value_invalid');`. The two `BEFORE INSERT` guards are present in the replayed schema and all 130 files apply. Keep a CI step that applies the full set to a fresh SQLite/D1 instance and fails on any statement error; that is what would have caught this.

#### M-02 — Closed: project-transfer bearer secret is sealed at rest

**Where:** `0111_project_platform.sql` (`secret TEXT`, `sealed_secret TEXT`), `project/directory/transfers.rs` (`open_secret`, `seal_legacy`), `project.rs` (calls `seal_legacy(env, &db, 100)` from the scheduled path).

**Now:** new transfers seal the secret with `auth_secrets::seal` and store it in `sealed_secret`; `secret` is a one-time legacy column that is cleared after a successful open. A periodic sweep reseals legacy rows. The claim/delete path compares the opened plaintext with `constant_time_eq`, so a D1/backup reader no longer learns the bearer credential.

**Residual (data, not schema):** a transfer imported with `sealed:unavailable` is not claimable until the sender reissues it; see [`data-import.md`](data-import.md) §6.5.

### High

#### M-03 — Project deletion is one synchronous cascade through the whole trigger graph

**Where:** `project/deletions.rs` `advance()`; `0111_project_platform.sql:44-56` creates `platform_project_deletions`.

**Impact:** `advance()` iterates the sorted tenant-table list and executes `break 'outer` whenever a table returns fewer than `BATCH` rows — including when the table is completely empty. `TABLES` is alphabetical, so a project with no `platform_account_tokens` rows (the common case) exits on the first table with `deleted=0`, `used=0`; the guard is false and the code advances to `stage='project'` and deletes the project row. The project `DELETE` then cascades every remaining tenant table in one statement, which is exactly the unbounded cascade M-03 is meant to avoid. Even when the first table has rows, the same break stops the scan after the first short table.

**Additional impact:** the scheduled caller runs `advance_pending` from `prune_sessions`, not a dedicated deletion job; a project with a stuck `stage='tenant'` row can be retried forever, and a `done` row is never pruned. The project-deletion table has no FK to `platform_projects` (intentional so the job survives the row), but completed jobs accumulate.

**Fix:** Treat `<BATCH` as “this table is drained, move to the next table”, not “stop scanning”. Track `sawRows`/`scannedAll` separately; only advance to `stage='project'` after a complete pass over every table returns zero rows. Do not delete the project row while any tenant table still has rows. Add a test with the first table empty and a later table populated, and assert the project row survives until the later table is drained. Wire `advance_pending` into its own scheduled task and prune `stage='done'` jobs after a retention window.

#### M-04 — The outbox rebuild fixes future reuse only for non-empty tables, and is a full-table rewrite

**Where:** `0004_account_preferences.sql` (original `id INTEGER PRIMARY KEY`, no `AUTOINCREMENT`), `0130_outbox_autoincrement.sql` (the fix), `realtime.rs` (`SELECT max(id)`), `realtime/delivery.rs` (`WHERE id > cursor`), `workers/maintenance.rs` (delete dispatched rows after 7 days).

**Impact:** `0130` correctly changes the outbox to `id INTEGER PRIMARY KEY AUTOINCREMENT` and copies existing rows with their ids, so a non-empty outbox seeds `sqlite_sequence` to the current high-water mark. Several problems remain:

- **An already-empty outbox has no high-water to copy.** If retention already emptied the table before `0130`, the migration creates `sqlite_sequence` at `0` and the next event gets id `1`. A client whose cursor was `500` still misses that event. The migration cannot recover an id that no longer exists; it only prevents future reuse after the first post-migration insert. A one-time client reconnect after the migration is required, or the cursor must become `(created_at,id)`/timestamp-based. The same reused id also collides with `platform_webhook_deliveries`' unique `(outbox_id,webhook_id)`: a pending delivery that survived the outbox row can cause the new event's fanout to be skipped by `ON CONFLICT DO NOTHING`.
- **The migration is a full-table rewrite.** It copies the whole outbox and every dependent ledger (event log, realtime ACL, webhook deliveries, function payloads/origins/jobs) into scratch tables, deletes the live rows, drops and recreates the outbox, restores everything, and recreates 26 triggers and three indexes. On a database with millions of outbox/webhook rows this can exceed D1's 30-second statement budget and temporarily doubles the storage of those tables against the 10 GB limit. A failure rolls back cleanly, but the tenant remains unpromotable.
- **Its webhook copy is stale relative to the current `0106`.** `0130` copies/restores a fixed column list that predates `claim_token` (`0106`). Since `0106` no longer has an outbox FK, `0130` does not need to park `platform_webhook_deliveries` at all. As written, an in-flight `sending` delivery loses its claim token on restore (it becomes the column default `''`), so the worker that owns it cannot settle it; the row later retries and may duplicate a webhook.

The migration also hard-codes the final definitions of 20 triggers on other tables. That is correct for the current linear history, but it will silently revert a trigger changed by any future branch that lands before `0130` and is later merged.

**Fix:** Keep `0130` for the permanent fix, but establish a one-time cursor reset/reconnect during promotion. Seed a durable `platform_outbox_high_water` row from the greatest id still present in any outbox-dependent ledger before cleanup; if all are empty, document that old cursors are invalid and force a full realtime resync. Remove the `platform_webhook_deliveries` park/delete/restore block from `0130` because the current `0106` removes that FK; it both shrinks the migration and prevents the `claim_token` loss. Run the migration against a production-sized copy and record its duration against the 30-second migration budget. Add a schema test that compares the recreated trigger SQL with the live schema after `0130`.

#### M-05 — In-place edits to already-authored migrations create unrepairable schema drift

**Where:** `0106_webhooks.sql` (removes the old `outbox_id ... ON DELETE CASCADE`, adds `claim_token`/retention index), `0112_vcs.sql` (adds the `claim` column and expiry), `0111_project_platform.sql` (adds the deletion table), and the earlier edits to `0107`, `0109`, `0118` and `0104`. These files were changed while the migration set was already in the tree.

**Impact:** The current files are correct; the problem is delivery. Wrangler tracks applied migrations by filename only; it does not re-run a file whose contents changed. A database that applied the old `0106` still has the outbox FK and no `claim_token`; a database that applied the old `0112` has no `claim`/expiry columns. The current Worker code binds the new columns, so those databases fail at runtime even though `migrations list` says everything is applied. `0139` and `0140` show the right repair pattern for new work, but they do not retroactively fix the old in-place edits.

**Fix:** Treat migration files as immutable once merged. Land corrections as new migrations. Add a CI check that hashes every migration file and compares it with a committed lockfile, or a `schema_migrations_checksums` table maintained by the deploy job. Before promotion, inspect the remote `d1_migrations` and the actual table SQL (`sqlite_master`) for `platform_webhook_deliveries`, `platform_vcs_state_locks`, `platform_vcs_pkce` and `platform_project_deletions`; if an old shape is present, ship a repair migration rather than relying on the edited file.

#### M-08 — VCS jobs are consumed, but only after webhook traffic, and builds still do not run

**Where:** `0112_vcs.sql` creates `platform_vcs_jobs`; `vcs.rs` `scheduled()` claims a bounded batch, records terminal state and prunes; the only caller is the webhook handler (`vcs.rs`, "fallback consumer … not wired the scheduled hook yet").

**Impact:** The unbounded-growth finding is fixed: jobs are claimed with a lease, `webhook`/`installation` kinds are marked `done`, `build` kinds retry with backoff and expire to `failed` after 10 attempts or 7 days ("No compute consumer is configured for VCS builds"), and terminal rows are deleted after a 7-day retention. What remains is that **no Cron task calls `vcs::scheduled`**: progress and pruning depend on another VCS webhook arriving. A deployment with no further VCS traffic keeps pending rows and old terminal rows, and a push still creates no deployment. The failure is now honest (a `failed` job with a reason), but the feature is not complete.

**Fix:** Add `vcs::scheduled` to the Cron matrix next to `migrations::scheduled`, with its own interval and `platform_worker_jobs` ledger entry, or document that VCS jobs are webhook-driven by design. Add the build consumer before advertising Git deployments.

#### M-09 — Closed: global unique IDs are now project-scoped

**Was:** `platform_project_keys` and `platform_client_registrations` were unique on `id` alone, so a user-supplied key/platform ID in project A blocked the same ID in project B and acted as a cross-tenant existence oracle.

**Now:** `0139_project_scoped_ids.sql` replaces `platform_project_keys_ids` with `(project_id,id)`, rebuilds `platform_client_registrations` with a unique index on `(project_id,id)`, and recreates the host view/triggers unchanged. The API paths use `(project_id,id)` conflict targets.

#### M-10 — `0131` fixes relation integrity but silently drops orphan edges

**Where:** `0131_relation_integrity.sql`; the `WHERE EXISTS` filter drops any edge whose project, collection or record is missing.

**Impact:** The tenant/record FKs and cascades are a real improvement and close the project-deletion leak. The migration is not lossless, however: every pre-existing edge that fails one of the five `EXISTS` checks is silently discarded, with no count, no quarantine table and no way to distinguish an intentional stale edge from a relation whose record was written before the edge. On a production migration this can be a silent data loss that is only noticed when a many-to-many UI loses links.

**Fix:** Insert rejected rows into a `platform_record_relations_orphans` table (or write a count to the migration log) before dropping them, and fail the migration if the orphan count exceeds an expected threshold. Add a pre-flight query that classifies each rejection reason.

### Medium

| ID | Finding | Where | Impact | Fix |
|---|---|---|---|---|
| M-11 | `jwt_session_owners` grows forever | `0019_session_jwt_ownership.sql`; `workers/deletes.rs` deletes sessions only | One row per session ever created; unbounded on the 10 GB database. Retaining ownership is security-relevant, but forever is not required once the JWT lifetime has passed | Add `expires_at_ms` (or `observed_at_ms`) and prune after the maximum JWT lifetime; keep `ambiguous` rows longer if needed |
| M-12 | Compute-variable FK uses a generated column with no matching index | `0049_project_variables.sql`; index is on `resource_kind`, FK is on `compute_kind` | Resource deletion scans all project variables; `EXPLAIN` only uses the project prefix | Add `(project_id, compute_kind, resource_id, resource_sequence)` or change the FK to a non-generated `resource_kind` |
| M-13 | Review FKs are indexed by sequence, not by the FK id | `0109_reviews.sql` | Deleting a review scans all findings/events in the project to resolve the FK | Add `(project_id, review_id)` indexes; keep sequence indexes for ordering |
| M-14 | Missing FK support indexes on several tables | `0039_static_site_assets.sql` (asset_set), `0063_oauth2_login_proofs` (identity), `0072_messaging_push_ledger.sql` (ledger_id), `0013_storage.sql` (bucket_generation), `0038` (worker bundle resource); the `platform_schema_jobs` collection FK is now covered by `0142_sql_hot_path_indexes.sql` | Cascades scan the child table by project prefix; noticeable at scale, invisible in small tests | Add the remaining child-key indexes; verify plans for each cascade |
| M-15 | Closed: VCS PKCE/state locks now have a TTL and a prune | `0112_vcs.sql:85-104` adds `expires_at_ms` + indexes on `platform_vcs_pkce`/`platform_vcs_state_locks`; `vcs.rs` `prune_jobs` deletes expired rows in bounded batches | Abandoned flows no longer accumulate; the prune runs whenever the VCS consumer runs (see M-08 residual) | Wire `vcs::scheduled` to Cron (M-08) |
| M-16 | Closed: expired project transfers are pruned | `0141_retention.sql` adds `platform_project_transfers_expiry`; `retention.rs` deletes rows past `expires_at_ms` with a one-day grace in the `delivery` sweep | Expired rows now leave in bounded batches on the Cron matrix | Keep the grace window if a slow recipient must still claim |
| M-17 | Probe signals and usage gauges have no retention | `0118_alerts.sql` (`platform_monitor_probe_signals`), `0110_notifications_usage.sql` (`platform_usage_gauges`), writers `alerts/evaluate.rs` and `workers/stats.rs` | Probe readings per monitor per check and gauge points per change accumulate forever; the 10 GB limit is reached by time alone | Prune probe signals before the monitor's window needs them; compact gauges to one point per bucket or apply a per-project retention window |
| M-18 | Two read-only tables still have no producer in this Worker | `0110_notifications_usage.sql` (`platform_usage_events`), `0118_alerts.sql` (`platform_monitor_usage_metrics`); readers `usage.rs`, `alerts.rs` | The API can read empty series forever, and a usage monitor never fires because its metric source is empty. Notifications and probe signals now have producers (`notifications/producer.rs`, `alerts/evaluate.rs`) | Land the request-metrics and usage-metrics producers with bounded retention, or mark those charts/features unsupported |
| M-19 | Closed: migration history has a retention window | `retention.rs` `SQL_MIGRATIONS` deletes terminal (`failed`/`completed`) rows after 30 days once the claim has expired, bounded by `LIMIT` | History no longer grows forever; a running job is never deleted | Keep failures longer if audit requires (`_APP_MAINTENANCE_RETENTION_MIGRATIONS`) |
| M-20 | Scratch batch tables only clean up on the success path | `0075_record_create_batches.sql`, `0077_record_mutation_batches.sql`, `0098_record_delete_plan.sql`; inline deletes in `records/writes/bulk.rs`, `records/writes/mutations.rs`, `records/writes/cascade.rs` | A Worker crash between staging and cleanup leaves rows with no timestamp, so no sweep can find them; tokens/scopes are random so rows accumulate | Add `created_at_ms` and a scheduled bounded delete by age; or use a per-invocation temporary mechanism |
| M-22 | `platform_user_prefs_updated` and `platform_user_registered` can insert NULL `created_at` | `0004_account_preferences.sql`, `0017_identity.sql`; `platform_outbox.created_at` is `NOT NULL` | A legacy/imported user without `$updatedAt`/`$createdAt` in `account_profile` causes the prefs update or user creation to abort in the trigger | Use `coalesce(json_extract(...), strftime(...))` or a stored timestamp column |
| M-23 | Disabling a user no longer clears account tokens | `0028_blocked_account_tokens.sql` intentionally drops the `enabled` branch from `0027_account_tokens.sql` | Password-reset/login tokens for a disabled user survive until expiry. Use paths check `enabled=1`, so this is defense-in-depth rather than immediate account takeover | Restore an `enabled=0` branch, or document why disabled-user tokens must remain; add a test on the disable path |
| M-24 | Target sequence ordering has no uniqueness guarantee | `0101_target_sequences.sql`; the order index is non-unique | Concurrent/retried target inserts can share a `sequence`; message recipient order becomes non-deterministic | Add `UNIQUE (project_id, sequence)` if the reference guarantees it, and handle the migration's `INSERT OR IGNORE` duplicates first |
| M-25 | Webhook sequence is non-unique | `0106_webhooks.sql`; creation uses `max(sequence)+1` | Two webhooks can share a sequence under concurrency; list ordering ties | Add `UNIQUE (project_id, sequence)` and retry on conflict |
| M-26 | Video/rendition/profile and schedule resource references lack FKs | `0107_videos.sql` (`profile_id`), `0111_project_platform.sql` (`schedules.resource_id`), `0107_videos.sql` (`bucket_id`/`file_id`) | Deleting a profile/resource/file leaves rows pointing at missing IDs; API views can return dangling references | Add composite FKs where the parent key is stable; otherwise add explicit cleanup in the resource-delete path |
| M-27 | Client registration writes recompute the project host list | `0034_project_platforms.sql`, view `platform_registered_hosts` and three triggers (recreated by `0139`) | Every platform create/update/delete scans up to 1,000 registrations and rewrites `platform_projects.platform_hosts` JSON, serializing writes for that project | Compute the host list on read, or maintain it in a small normal table with an indexed lookup instead of a JSON aggregate trigger |
| M-28 | Session-limit and target-cleanup triggers rewrite user JSON on login | `0030_auth_devices.sql`, `0067_messaging_target_sessions.sql` | A login can delete sessions and rewrite `account_profile.targets` for the user; churn multiplies JSON scans and writes | Move max-session eviction and target cleanup to a bounded worker after session creation; keep the trigger only for correctness-critical deletes |
| M-29 | Deployment-detach trigger scans proxy rules per deployment | `0047_deployment_mutations.sql`; JSON predicates | Deleting a function/site with D deployments scans all project proxy rules D times and updates the resource each time; project deletion multiplies it | Promote the deployment identifiers to indexed columns, or delete the dependent rules once per resource instead of per deployment |
| M-30 | Video cascades emit an outbox event per child row | `0107_videos.sql` | Deleting one video emits delete events for the video, each rendition and each caption; each event fans out to webhooks and realtime ACL | Suppress outbox emission when the parent is being cascade-deleted, or batch the event with a parent identifier |
| M-31 | Storage cleanup updates the bucket once per file | `0013_storage.sql` | Deleting a bucket/project with N files performs N `UPDATE`s of the same bucket row and N `storage_gc` inserts | Recompute the bucket total once in the delete path; queue objects in a batched statement |
| M-32 | Identity-email ownership has no reverse index and retains conflict PII | `0104_identity_email_ownership.sql`; owner FK to `platform_users` but PK is `(project_id,email)`; `platform_identity_email_conflicts` has no cleanup | Deleting a user scans the owner table to find its rows; the conflict table keeps plaintext emails indefinitely after the operator resolves them | Add `(project_id,user_id)` on `platform_identity_email_owners`; prune or anonymize conflict rows after review |

M-01 (record fulltext write amplification) remains closed by `0132_record_search_index.sql`: the external-content mapping table, by-rowid delete and backfill through `platform_schema_jobs` are in the replayed schema.
M-06 (cleanup indexes) remains closed by `0135_cleanup_indexes.sql` and `0137_worker_cron.sql`; unlike the previous snapshot, both now apply.
M-07 (compute deployments by resource) is closed by `0140_compute_deployment_lookup.sql`; the replayed schema has `platform_compute_deployments_by_resource` on `(project_id, resource_kind, resource_id, resource_sequence, source_sequence DESC, created_at_ms DESC, id)`.
M-21 (non-`STRICT` `platform_record_relations`) is closed by `0131`; the live table is `STRICT` with tenant FKs.

### Low

| ID | Finding | Where | Impact / Fix |
|---|---|---|---|
| L-01 | Replay is not idempotent outside Wrangler | `0026`, `0027`, `0029`, `0049`, `0139` rename/drop/recreate; seed `INSERT`s in `0001`, `0018`, `0019`, `0034`, `0048`, `0057` | Expected under `d1_migrations`, but a custom re-apply/splitter will fail or lose data. Always use the Wrangler ledger; add a test that rejects a changed filename for an applied migration |
| L-02 | Numbering gaps and stale docs | `0102`, `0115`–`0117`, `0120`–`0129`; `docs/deployment.md` describes an earlier count | Harmless for Wrangler because it tracks names. Do not renumber applied files; add a lockfile and confirm remote `d1_migrations` |
| L-03 | FTS shadow storage | All 13 FTS5 tables; 65 shadow tables | Duplicates indexed text on top of the source rows. Fine for small tenants; include in the 10 GB budget and monitor `platform_*_search*` growth |
| L-04 | Global random object keys are not tenant-prefixed | `0013_storage.sql`; `storage/files/upload.rs` (`fullboard/files/{random}`) | Random keys avoid collisions and authorization always checks `project_id`, but an operator cannot tell the tenant from the object key; a leaked key is a bearer locator. Prefix with the project ID if operations need tenant attribution |
| L-05 | `platform_event_log` has no cascade | `0005_event_delivery.sql` | Maintenance deletes it before the outbox, and the FK is `NO ACTION`. Any future outbox delete path must repeat the order. Add `ON DELETE CASCADE` in a rebuild or document the ordering |
| L-06 | OIDC JWKS cache entries are never pruned | `0060_oidc_native.sql` | Cache keyed by URL; stale provider URLs survive project deletion. Small; add a TTL/prune when touching the OIDC task |
| L-07 | Sequence trigger inserts omit column lists | `0109_reviews.sql`, `0118_alerts.sql`, `0021_teams.sql` | `INSERT INTO ... VALUES` depends on column order. Add explicit column lists so a later `ALTER` cannot silently reorder |
| L-08 | Outbox payload and migration response share the 2 MB row limit | `0004`, `0108`, `0106` | A near-limit document duplicated into the outbox/webhook delivery can exceed D1's 2,000,000-byte row limit. Validate the document size against the remaining budget or store a reference |
| L-09 | `platform_record_relations` and scratch tables use `IF NOT EXISTS` while peers do not | `0093`, `0098`, `0131` | Inconsistent idempotency. Harmless under a ledger, but it hides a wrong pre-existing schema instead of failing |

## 5. D1 compatibility and platform assumptions

The migrations use only features D1 documents as supported. The risks are limits and behavior, not syntax:

| Assumption | Status | Action |
|---|---|---|
| `STRICT` tables | Supported; all 153 application tables use it | Keep it |
| FTS5 (`fts5`, `unicode61 remove_diacritics 2`) | Supported by D1 | Safe after `0132_record_search_index.sql`; test the external-content mapping under load |
| JSON functions (`json_valid`, `json_type`, `json_extract`, `json_each`, `json_group_array`) | Supported | Fine; note `json_group_array` order is not guaranteed |
| Partial and expression indexes | Supported; all expressions here are deterministic (`lower`, `json_extract`, `length`) | Fine. Verify `platform_sessions_provider_subject` and `platform_compute_branch_deployments` on a remote staging DB |
| `GENERATED ALWAYS ... VIRTUAL` | Supported by SQLite/D1 | Fine, but the generated-column FK in M-12 needs its own index |
| `ALTER TABLE ... RENAME` rebuilds | Supported; all 130 files apply with FKs on | Fine for these files; future rebuilds that introduce FKs over orphan data need `PRAGMA defer_foreign_keys=ON` or a data cleanup |
| `unixepoch('subsec')` | Requires SQLite ≥ 3.42 | The repository does not pin the D1 SQLite version. Verify on the target D1 before promotion; if unavailable, replace with `CAST(strftime('%s','now') AS INTEGER)*1000` |
| `WITH ... MATERIALIZED`, window functions, `ON CONFLICT ... WHERE` | Supported by modern SQLite | Fine |
| `CREATE TABLE ... AS SELECT` (0130 scratch tables) | SQLite core; not called out in the D1 SQL-statements page | Verify on a remote staging database; if D1 rejects it, replace the scratch copies with explicit `CREATE TABLE` + `INSERT ... SELECT` |
| `PRAGMA`, `VACUUM`, `ATTACH`, savepoints | Not used | Fine |
| 100 KB SQL statement limit | Largest statement 3,418 bytes | Fine |
| 100 columns per table | Maximum 43 | Fine |
| 2 MB row limit | Documents, outbox payloads and webhook deliveries are duplicated | Validate near-limit documents; see L-08 |
| 10 GB per database, single platform database for all tenants | Architectural limit | The unbounded tables in §7 make this reachable. Either archive old tenants or split per-tenant databases; D1 itself recommends smaller per-tenant databases |
| 30 s per query, one database single-threaded | Trigger cascades and the `0130` rewrite can exceed it | M-03/M-04 are the concrete failures; no migration can fix the single-threaded property |

## 6. Tenant isolation

**What is correct:**

- Every project-scoped application table either starts its primary key with `project_id` or has a leading `project_id` index. Tenant list/lookup paths use that prefix.
- Composite foreign keys generally include `project_id` on both sides, which prevents cross-project references even when IDs collide (sessions, memberships, data records, collections, deployments, messaging, transactions, reviews, videos, webhooks).
- Unique constraints are project-scoped for users (email/phone), sessions, memberships, collections, records, deployments, messaging, reviews, videos, webhooks, migration jobs, project keys and client registrations (`0139`).
- Proxy domains and hostnames are intentionally global; a domain cannot be claimed by two projects. `platform_jwt_session_owners.session_id` is intentionally global to detect cross-project token reuse.

**What is wrong or risky:**

1. **`platform_record_relations` tenant integrity is fixed by `0131`:** project/collection/record FKs now cascade, and the table is `STRICT`. The remaining issue is the migration's silent drop of pre-existing orphan edges (M-10), not the live schema.
2. **Project-scoped tables without a `project_id` FK:** `platform_outbox` (blanks on project delete), `platform_proxy_hostnames` (must survive for remote deletion), `platform_jwt_session_owners` (security ledger), `platform_record_delete_plan` (scratch), `platform_function_input_gc` (GC), `platform_compute_build_objects` (GC). The last two have no project cleanup; they rely on GC and can outlive the project briefly. Document each exception in the table's comment.
3. **Two installation sources of truth:** `platform_review_installations` (`0109`) and `platform_vcs_installations` (`0112`). `0109` says the API mirrors VCS-only installations and writes `reviewNewRepositories` to both. There is no FK or reconciliation job. If a write to one succeeds and the other fails, reviews and VCS disagree. `vcs-sql` writes both in one pass (`data-import.md` §2), but runtime writes still need a reconciliation task or a collapse to one table with a compatibility view.
4. **Global object keys are not tenant-scoped (L-04).** Authorization is correct, but operational attribution and leak blast radius are worse than a prefixed key.
5. **Identity-email ownership is enforced by `0104`**, but `platform_identity_email_conflicts` stores plaintext emails without a project FK or cleanup (M-32), and `platform_identity_email_owners` has no `(project_id,user_id)` index for the user-delete cascade.

## 7. Retention and cleanup

`workers/**` and the module sweeps cover more than the obvious tables, but the following are unbounded or rely on an inline cleanup that can be skipped:

| Table | Producer | Sweep | Status |
|---|---|---|---|
| `platform_outbox` | every audited mutation/trigger | `retention.rs` `outbox`: 7-day event window, 14-day audit window, 180-day console audit | Swept in bounded batches; undispatched rows are never aged out (M-04) |
| `platform_event_log` | queue consumer | deleted with outbox | Bounded by outbox |
| `platform_sessions` | auth | `workers/deletes.rs` | Swept; `0135` expiry index |
| `platform_file_tokens` | storage tokens | `workers/deletes.rs` | Swept; `0135` partial expiry index |
| `platform_session_refresh` | OAuth refresh | `workers/maintenance.rs` | Swept; `0135` expiry index |
| `platform_transactions` | transactions API | `workers/database.rs` | Swept; `0135` expiry index |
| `platform_list_cache` | list reads | `records.rs` prune | Swept, indexed by `expires_at_ms` |
| `platform_record_operator_runs` | filtered operators | `records.rs` prune | Swept, indexed by `expires_at_ms` |
| `platform_presences` | realtime | `presences.rs` prune | Swept, indexed |
| `platform_auth_attempts`, `platform_auth_devices`, `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_tokens`, OAuth2 flows/proofs | auth | `events.rs` + module sweeps | Swept, indexed |
| `platform_account_tokens` | email/recovery | `account/email_tokens` maintain | Swept, indexed |
| `platform_messaging_delivery_plans` | messaging | `retention.rs` `delivery` | Swept 7 days after terminal message |
| `platform_messaging_messages` | messaging | `retention.rs` `delivery` | Swept 30 days after terminal status; a live delivery plan or a message schedule keeps the row |
| `platform_messaging_push_ledger` | MQTT/push | `messaging/dispatch/mqtt.rs` | Swept 7 days; publications cascade |
| `platform_mqtt_connections/rates/cursors` | MQTT | `mqtt/auth.rs` | Swept, indexed |
| `platform_site_logs`, `platform_function_executions` | delivery/runtime | module prune | Swept, indexed |
| `platform_webhook_deliveries` | outbox trigger | `webhooks/delivery.rs` | 7-day terminal / 30-day pending; current `0106` has no outbox FK and a `(status,created_at_ms)` index. `0130` still parks/restores it without `claim_token` (M-04) |
| `platform_usage_events` | no producer in this Worker (`usage-sql` importer only) | `retention.rs` `logs` | Swept 180 days; `0135` time index |
| `platform_usage_gauges` | `workers/stats.rs` | none | **Unbounded** on value change (M-17) |
| `platform_storage_gc`, `platform_storage_upload_gc`, `platform_compute_build_objects` | storage/compute | `storage/gc.rs`, `compute_builds/objects.rs` | Swept |
| `platform_compute_deployments` | compute API | `retention.rs` `logs` | Failed/canceled rows swept after 30 days when not active/latest and no build lease holds them |
| `platform_jwt_session_owners` | session trigger | none | **Unbounded**, one row per session ever (M-11) |
| `platform_vcs_jobs` | VCS webhooks | `retention.rs` `delivery` + `vcs/jobs.rs` | Terminal rows after 7 days, bounded; the consumer itself still runs from the webhook path only (M-08) |
| `platform_vcs_pkce`, `platform_vcs_state_locks` | VCS OAuth | `retention.rs` `auth` | Expired rows pruned in bounded batches (M-15) |
| `platform_monitor_probe_signals` | `alerts/evaluate.rs` (not scheduled) | none | **Unbounded** if the evaluator runs (M-17) |
| `platform_notifications` | `notifications/producer.rs` (from outbox + monitor alerts, drained lazily) | `retention.rs` `delivery` | Swept after 90 days, plus a one-day dangling-project grace (M-18 residual: lazy drain) |
| `platform_monitor_usage_metrics` | none in tree | none | **Unbounded** if a writer lands (M-18) |
| `platform_migrations` | migrations API | `retention.rs` `delivery` | Terminal rows after 30 days once the claim expires (M-19 closed) |
| `platform_project_transfers` | console transfers + `project-transfers-sql` | `retention.rs` `delivery` | Expired rows deleted with a one-day grace (M-16 closed) |
| `platform_identity_email_conflicts` | `0104` conflict scan | none | Plaintext conflict emails persist forever; no PK/FK/project cascade |
| `platform_project_deletions` | `project/deletions.rs` | none | Completed jobs are never pruned; table has no project FK by design; loop bug in M-03 |
| `platform_review_events/findings/usage/learnings` | reviews API + `reviews-sql` | none | Review history grows; missing review FK indexes (M-13) |
| `platform_record_batch`, `platform_record_delete_plan` | record writes/deletes | inline only | Crash leftovers have no timestamp (M-20) |
| `platform_record_relations` | relation writes + `records-sql`/`record-relations-sql` | project/collection/record cascade after `0131` | Bounded by its parents; the `0131` migration drops old orphans (M-10) |
| `platform_record_import_parts` | `records-sql` staging | cascade only | No timestamp; a failed import leaves staging rows until the parent record is deleted |
| `platform_function_event_payloads` | function events | `event_dispatch.rs` | Bounded while jobs make progress; a stuck job retains payload and blocks outbox cleanup via `RESTRICT` |
| `platform_oidc_jwks` | OIDC | none | Stale URL entries (L-06) |

## 8. Top 10 risks

| # | Risk | Severity | Evidence | First fix |
|---:|---|---|---|---|
| 1 | Project deletion falls back to the unbounded cascade because the deletion worker stops at the first short/empty table | High | M-03 (`project/deletions.rs`, `0111`) | Fix the scan loop; delete only after every tenant table is drained |
| 2 | `0130` cannot recover an already-deleted outbox high-water, copies every ledger, and its stale webhook scratch list loses `claim_token` on restore | High | M-04 (`0004`, `0130`, `0106`, `realtime/delivery.rs`) | Seed a durable high-water, force one cursor reset, remove the webhook copy, size-test the rebuild |
| 3 | In-place edits to applied migrations cannot reach a database that applied the old file, while the Worker expects the new columns | High | M-05 (`0106`, `0112`, `0111`, `0104`) | Freeze applied files, ship repairs as new migrations (`0139`–`0142` pattern), lock hashes in CI |
| 4 | `0131` silently drops pre-existing relation edges that fail its new FKs | High | M-10 (`0131`) | Quarantine/count orphans before dropping them |
| 5 | No retention for JWT ownership, usage gauges, probe signals, review history and identity conflicts | High | M-11, M-17, M-13, M-32; §7 | Add bounded prunes per table and a per-tenant capacity alarm |
| 6 | One 10 GB D1 database holds every tenant | High | §1, §5 | Archive old tenants or split per-tenant databases before the limit |
| 7 | VCS jobs are only drained by webhook traffic, and builds still never execute | Medium | M-08 (`vcs.rs` `scheduled`, no Cron entry) | Add `vcs::scheduled` to the Cron matrix; land the build consumer or document the limitation |
| 8 | Trigger write amplification on a single-writer database | High | §1 (21 triggers on `platform_users`), M-27–M-31 | Batch or move trigger work into workers where correctness allows |
| 9 | Missing FK support indexes make cascades scan project-wide | Medium | M-12, M-13, M-14 | Add child-key indexes and assert the plans |
| 10 | Identity-email conflict rows keep plaintext PII and owner lookup has no reverse index | Medium | M-32 | Add `(project_id,user_id)`, prune/anonymize conflicts |

## 9. Migrations that look safe

“Safe” here means **no open Critical or High finding of its own** in this audit. Every file still inherits the platform-wide risks (single 10 GB D1 database, trigger write amplification, raw replay is not supported) and any later migration that alters its tables.

**Files named by an open Critical/High finding:** `0004`, `0038`, `0104`, `0106`, `0107`, `0109`, `0111`, `0112`, `0118`, `0130`, `0131`. `0139`–`0142` are repair/access-path migrations; they are safe to apply and are the model for future fixes. All other files carry only Medium/Low caveats (§4) or none.

Notes:

- `0033`/`0034` originally introduced the global-unique ids; `0139` repairs them without re-editing those files. Treat the pair as historical shape only.
- `0035`–`0037` intentionally use global domain/hostname uniqueness; that is a tenant-isolation feature, not a bug.
- `0046` is safe because deleting a function cascades `platform_function_schedules`; it is the separate `platform_schedules` table in `0111` that lacks an FK.
- `0051` and `0054` rely on the GC task rather than an FK, which is intentional but worth monitoring.
- `0063` has no Critical/High finding; its missing identity lookup index is M-14.
- `0074`/`0076` only redefine the realtime ACL trigger; the final definition is the one in `0097`.
- `0119` is bounded (one row per scheduled task name).
- `0132_record_search_index.sql` closed M-01; the old `0103` FTS design is superseded.
- `0134` is fixed and safe; keep the CI replay gate that proves it.

**Files edited in place after authoring:** `0104`, `0106`, `0107`, `0109`, `0111`, `0112`, `0118` (M-05 process risk). These are not counted as schema defects, but a database that applied an earlier revision will not receive the current DDL through Wrangler.

## 10. Verification limits

- The replay proves SQLite syntax, ordering, FK targets and trigger creation. It does not prove D1 remote behavior, D1's current SQLite version, or Miniflare parity.
- The local D1 state is at 99 applied migrations, so no route using `0100`–`0142` was exercised here. Production must apply the full set before serving traffic; `0130` additionally needs a production-sized duration test because it rewrites the outbox and its ledgers.
- The static Rust-literal prepare sweep of the previous revision was not re-run; a schema change can still break a dynamic query that only a compile/prepare pass would find.
- The Worker and migration trees are under active edit. Re-run the replay after any migration edit, especially for line numbers, the in-place migration drift in M-05, and the trigger definitions recreated by `0130`/`0131`/`0139`.
- No remote credentials, Cloudflare account, or network were used. No migration, Rust, configuration, RFC, or existing document was modified.