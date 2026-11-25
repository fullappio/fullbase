# SQL index audit — hot routes and Cron sweeps

Read-only audit plus one additive migration. No existing migration, Rust source,
RFC or other document was changed. `0142_sql_hot_path_indexes.sql` adds indexes
only: no column, table, trigger, foreign key or row is dropped or rewritten.

| | |
|---|---|
| Scope | List routes under `crates/fullboard/worker/src/**` and the Cron sweeps registered in `events.rs` / `workers/**` |
| Migration snapshot | 131 files at the verified snapshot; `0141` and `0143`–`0145` landed by concurrent changes while this audit ran; this audit’s file is `0142` |
| Verification | Every migration replayed into SQLite 3.53.4 through `node:sqlite` with `PRAGMA foreign_keys=ON`; `EXPLAIN QUERY PLAN` on each statement; executable proof in `crates/fullboard/migration/fixtures/sql-index-proof.mjs` |
| Result | 16 list statements (17 endpoints) and 28 sweep/claim statements use an index with no table scan; 14 indexes added; remaining scans are listed in §5 |
| Not executed | Any remote D1/Miniflare deployment or write. Plans are the local SQLite planner’s, not a production `EXPLAIN` on D1 |

## 0. Verdict

Every list route named in the audit brief now seeks an index (16 statements
cover 17 endpoints; the two session lists share one query). The new indexes
close the five statements that still scanned a whole table on a hot path — the
migration claim, the notification producer cursor, the project-deletion poll and
the two mail-delivery recovery sweeps — plus the messaging `ready` dispatch, the
passkey prune, the proxy-hostname lease sweep, the console monitor lookup and
three missing tenant/FK child indexes.

Two scans remain that an index cannot fix: the `platform_team_role_grants`
view is evaluated per authenticated request without a tenant predicate, and the
health census reads whole tables by design. Both are listed in §5 with the code
change each needs; neither is in the migration’s scope.

Numbering: concurrent changes added `0141_jobs_events`, `0143_account_keys`,
`0144_project_metadata_secrets` and `0145_retention` around this audit’s
`0142_sql_hot_path_indexes.sql`. The proof replays the whole directory in
filename order, so the index is verified against the final set, not a snapshot.

## 1. Method

1. Read `docs/migration-lint.md` (findings M-06, M-07, M-12 to M-14, M-32) and
   extracted every `CREATE INDEX` / `CREATE UNIQUE INDEX` from
   `crates/fullboard/worker/migrations/*.sql` (210 explicit indexes and 177
   implicit PK/UNIQUE autoindexes before `0142`; 224 explicit after it).
2. Extracted the list sources (`records.rs`, `storage/files.rs`,
   `account/users.rs`, `account/sessions.rs`, `account/user_sessions.rs`,
   `messaging/messages.rs`, `project/compute.rs`, `project/site_logs.rs`,
   `project/function_executions.rs`, `notifications.rs`, `migrations/jobs.rs`,
   `webhooks.rs`, `alerts.rs`, `storage/tokens.rs`, `teams/memberships.rs`) and
   the retention claims in `workers/**`, `migrations/jobs.rs`,
   `notifications/producer.rs`, `messaging/dispatch.rs`.
3. Replayed the whole set, then ran `EXPLAIN QUERY PLAN` for each statement
   with representative bindings. A statement passes when the plan contains a
   `SEARCH ... USING INDEX` line for its access path and no `SCAN <table>` line
   without `USING`.
4. Added only composite/partial indexes whose leading columns match the
   statement’s equality filters, and whose trailing columns carry the cursor
   order when SQLite can express it.

Reproduce:

```sh
node crates/fullboard/migration/fixtures/sql-index-proof.mjs
```

The proof also seeds two projects and checks scoped results, cursor order, the
claim/delete row counts and `PRAGMA integrity_check`.

## 2. Hot list routes

The proof asserts 16 statements; the two session endpoints share the same SQL.

`SEARCH` is the planner’s index seek. “Sort” is a page-level temporary B-tree,
never a scan of the table.

| Route | Table | Access path | Sort |
|---|---|---|---|
| `GET …/documents`, `…/rows` | `platform_data_records` | PK `(project_id,database_id,collection_id)`; catalogs by PK | yes, cursor |
| `GET …/buckets/:id/files` | `platform_storage_files` | PK `(project_id,bucket_id)`; bucket by PK | yes, cursor |
| `GET /v1/users` | `platform_users` | PK `(project_id,id)` | yes, cursor |
| `GET /v1/account/sessions` | `platform_sessions` | **`platform_sessions_user_created`** `(project_id,user_id,created_at_ms)` | no |
| `GET /v1/users/:id/sessions` | `platform_sessions` | **`platform_sessions_user_created`** | no |
| `GET /v1/messaging/messages` | `platform_messaging_messages` | UNIQUE `(project_id,sequence)` | id tie-break |
| `GET …/functions|sites/:id/deployments` | `platform_compute_deployments` | `platform_compute_deployments_by_resource` (`0140`) + resource PK | yes, cursor `CASE` |
| `GET …/sites/:id/logs` | `platform_site_logs` | `platform_site_logs_by_site` + resource PK | id tie-break |
| `GET …/functions/:id/executions` | `platform_function_executions` | `platform_function_executions_by_function` + resource PK | id tie-break |
| `GET /v1/notifications` | `platform_notifications` | `platform_notifications_list` | no |
| `GET /v1/migrations` | `platform_migrations` | UNIQUE `(project_id,sequence)` | no |
| `GET /v1/webhooks` | `platform_webhooks` | `platform_webhooks_project_sequence` | no |
| `GET /v1/monitors` | `platform_monitors` | `platform_monitors_order` | id tie-break |
| `GET /v1/alerts` | `platform_monitor_alerts` | `platform_monitor_alerts_order` / `_status` / `_monitor` | id tie-break |
| `GET …/files/:id/tokens` | `platform_file_tokens` | `platform_file_tokens_by_object` | yes, cursor |
| `GET /v1/teams/:id/memberships` | `platform_memberships` | `platform_memberships_confirmed_team` | yes, cursor |
| `GET /v1/users/:id/memberships` | `platform_memberships` | `platform_memberships_by_user` | yes, cursor |

### Cursor sorts that cannot be indexed

Records, files, users, file tokens, memberships and teams order by
`coalesce(source_sequence, rowid), id`. SQLite rejects `rowid` inside an index
expression (`no such column: rowid`), so no index can return that ordering
directly. These statements still seek the project prefix and read at most one
project bucket; the page is then sorted. The proof asserts this rejection so a
future “fix” does not add a silently unused index.

## 3. Cleanup sweeps and worker claims

| Statement | Table | Access path |
|---|---|---|
| `maintenance.outbox` / `event_log` | `platform_outbox`, `platform_event_log` | `platform_outbox_delivered`; event log by PK |
| `deletes.sessions` | `platform_sessions` | `platform_sessions_expiry` |
| `deletes.file_tokens` | `platform_file_tokens` | `platform_file_tokens_expiry` (partial) |
| `maintenance.refresh_nonces` | `platform_session_refresh` | `platform_session_refresh_expiry` |
| `database.transactions` | `platform_transactions` | `platform_transactions_expiry` |
| `maintenance.usage_events` | `platform_usage_events` | `platform_usage_events_retention` |
| `maintenance.delivery_plans` | `platform_messaging_delivery_plans` | `_retention` / **`_ready`** |
| `deletes.deployments` | `platform_compute_deployments` | `platform_compute_deployments_cleanup` |
| `deletes.canceled_uploads` | `platform_compute_uploads` | deployment cleanup index |
| webhook delivered / pending | `platform_webhook_deliveries` | `platform_webhook_deliveries_retention` |
| list cache | `platform_list_cache` | `platform_list_cache_expiry` |
| filtered operator runs | `platform_record_operator_runs` | `platform_record_operator_expiry` |
| presences | `platform_presences` | `platform_presence_expiry` |
| passkey prune | `platform_passkeys` | **`platform_passkeys_unverified`** (partial) |
| account-token recovery | `platform_account_tokens` | **`platform_account_tokens_recovery`** (partial) |
| MFA recovery | `platform_mfa_challenges` | **`platform_mfa_challenges_recovery`** (partial) |
| hostname lease reclaim | `platform_proxy_hostnames` | **`platform_proxy_hostnames_lease`** (partial) |
| hostname delete count | `platform_proxy_hostnames` | **`platform_proxy_hostnames_delete`** |
| project-deletion poll | `platform_project_deletions` | **`platform_project_deletions_due`** (partial, ordered index scan) |
| migration claim | `platform_migrations` | **`platform_migrations_claim`** |
| notification producer cursor | `platform_monitor_alerts` | **`platform_monitor_alerts_updated`** |
| console monitor lookup | `platform_monitors` | **`platform_monitors_lookup`** |
| messaging `ready` dispatch | `platform_messaging_delivery_plans` | **`platform_messaging_delivery_plans_ready`** |
| schema-job cascade/delete | `platform_schema_jobs` | **`platform_schema_jobs_collection`** |
| project-delete cascade | `platform_function_event_payloads`, `platform_record_operator_runs` | **`…_project`** on each |

`platform_project_deletions_due` is the one accepted
`SCAN … USING INDEX`: `stage <> 'done'` matches the whole partial index, so the
planner walks only unfinished jobs in `updated_at` order. It reads no table row
outside that queue.

## 4. Indexes added by `0142`

| Index | Table | Columns | Serves |
|---|---|---|---|
| `platform_schema_jobs_collection` | `platform_schema_jobs` | `project_id,database_id,collection_id,kind,key,action` | FK cascade; `catalog_writes` delete; `0132` job lookup |
| `platform_sessions_user_created` | `platform_sessions` | `project_id,user_id,created_at_ms` | both session lists |
| `platform_migrations_claim` | `platform_migrations` | `status,claim_until_ms,sequence` | `claim_next` (covering) |
| `platform_monitor_alerts_updated` | `platform_monitor_alerts` | `updated_at` | producer cursor `(updated_at,rowid)` |
| `platform_project_deletions_due` | `platform_project_deletions` | `updated_at` WHERE `stage<>'done'` | `advance_pending` |
| `platform_account_tokens_recovery` | `platform_account_tokens` | `delivery_attempt_at_ms` WHERE `delivery_state='sending'` | silent-attempt recovery |
| `platform_mfa_challenges_recovery` | `platform_mfa_challenges` | `delivery_attempt_at_ms` WHERE `delivery_state='sending'` | silent-attempt recovery |
| `platform_passkeys_unverified` | `platform_passkeys` | `created_at_ms` WHERE `verified=0` | passkey prune |
| `platform_proxy_hostnames_lease` | `platform_proxy_hostnames` | `lease_until_ms` WHERE `lease_id IS NOT NULL` | lease reclaim |
| `platform_proxy_hostnames_delete` | `platform_proxy_hostnames` | `delete_requested,provider_id` | delete backlog count |
| `platform_monitors_lookup` | `platform_monitors` | `id,project_id` | console lookup by monitor ID |
| `platform_messaging_delivery_plans_ready` | `platform_messaging_delivery_plans` | `phase,touched_at_ms,project_id,message_id` | ready-plan dispatch |
| `platform_function_event_payloads_project` | `platform_function_event_payloads` | `project_id` | project-delete cascade |
| `platform_record_operator_runs_project` | `platform_record_operator_runs` | `project_id` | project-delete cascade |

No new index has the same column signature and partial flag as an index already
defined by any other migration in the directory; the proof asserts that against
the schema without `0142`.

## 5. Remaining scans

These were re-checked after `0142`. None is a hot list route; each needs either a
code/view change or is deliberately bounded.

| Statement | Scan | Why an index does not fix it | Owner |
|---|---|---|---|
| `session.rs` session/user auth: `json_group_array(role)` over `platform_team_role_grants` | `platform_memberships` (twice) | The view is a `UNION ALL` with no tenant predicate; SQLite does not push the outer `(project_id,user_id)` correlation into a compound aggregate view. An index would only turn it into a full index scan per request | Rust: query the confirmed memberships by `(project_id,user_id)` directly, or store the grants as a real table |
| `account/authenticate.rs`, `login_tokens.rs`, `teams/memberships.rs`: reserved-email checks | `platform_identity_emails` | This is a co-routine over a compound view; each branch seeks (`platform_legacy_identity_emails` by project, `platform_identities` by project + lower(email)). The reported line is the view stream, not a base-table scan | None; keep the view |
| `health.rs` totals/size census | `platform_projects`, `platform_users`, `platform_data_records`, `platform_storage_files`, `platform_storage_buckets`, `platform_list_cache`, `platform_messaging_delivery_plans` | It counts every tenant by definition; an index cannot answer `count(*)` or `sum(length(...))` without reading the rows | Operations: cache the census, do not call per request |
| `workers/certificates.rs` certificate expiry | `platform_proxy_rules` | Predicate is `julianday(json_extract(document,'$.expireAt'))` plus two `coalesce` guards; only an expression index could serve it, and the sweep is hourly over a small table | Follow-up if proxy-rule volume grows |
| `workers/deletes.rs::exports` | `platform_storage_files` | Object-key prefix plus a JSON timestamp; already recorded as a known gap in `0135` | None |
| `workers/mail.rs` backlog census | `platform_account_tokens`, `platform_mfa_challenges` | Daily count of three delivery states; an index would still count every matching row | None |
| `workers/ledger.rs` worker ledger | `platform_worker_jobs` | Tiny config table: one row per scheduled task | None (documented exception) |
| `messaging/targets.rs` expired targets | `platform_users` | Target expiry lives inside the `account_profile` JSON array; no column index can express `json_each` | Follow-up if the scan exceeds its 100-row batch |
| `jobs.rs` claim (new `0141_jobs_events` table) | `platform_jobs_events` | Landed by a concurrent change while this audit ran; not part of the audited snapshot | Owning change: add `(status,received_at_ms)` |

Deliberately accepted index scans: `platform_outbox` pending
(`platform_outbox_pending`), `platform_schema_jobs` order
(`platform_schema_jobs_order`), `platform_storage_upload_gc` by primary key, and
the `project_deletions_due` queue above. Each index contains only the rows the
statement may touch; none scans the table.

## 6. Relation to `migration-lint.md`

- **M-06 (cleanup scans)** — closed by `0135`/`0137`; re-verified here. `0142`
  adds the four recovery/lease/queue indexes those findings did not enumerate.
- **M-07 (deployments by resource)** — closed by `0140`; the list plan seeks
  `platform_compute_deployments_by_resource`.
- **M-12 (compute-variable generated-column FK)** — not touched. The plan audit
  for hot routes does not reach it; it remains a cascade-only gap.
- **M-13 (review FK indexes)** — not touched, same reason.
- **M-14 (missing FK support indexes)** — partially closed: `platform_schema_jobs`,
  `platform_function_event_payloads` and `platform_record_operator_runs` now
  have their child index. The other M-14 tables (`static_site_assets`,
  `oauth2_login_proofs`, `messaging_push_ledger`, `storage_files` bucket
  generation, worker bundle resource) still scan only during a cascade and are
  left for a cascade-focused change.
- **M-32 (identity-email owner reverse index)** — not touched; user deletion
  still scans the owner table. No hot route plan depends on it.