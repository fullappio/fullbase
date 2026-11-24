# Data retention and cleanup audit — Rust Worker (Cloudflare)

| | |
|---|---|
| Scope | `crates/fullboard/worker` (D1 `PLATFORM`, R2 `FILES`/`FUNCTIONS`/`SITES`/`BUILDS`/`AVATARS`, queue and Cron), plus `crates/fullboard/migration/src/ops.rs` operator commands |
| Branch | Working tree at `2026-11-24`; read-only analysis, no code, migration or config change |
| Method | Schema rebuilt from all migrations in a scratch SQLite database, then cross-checked against every `DELETE`, `prune`, `collect_garbage` and Cron call in `src/` |
| Audience | Operator, reviewer, privacy owner |
| Related | [`docs/data-model.md`](data-model.md) §7 (schema-level retention matrix), [`docs/operations.md`](operations.md) §3 (backup and time travel), [`docs/backup-restore.md`](backup-restore.md) (local snapshot harness), [`docs/deployment.md`](deployment.md) §11.7 |

This document audits **what is kept, for how long, by what, and what is never removed**. It
does not replace the schema reference in `docs/data-model.md`; it adds the enforcement view:
which scheduled task or operator command actually deletes each family, how much it can delete
per day, which deletion paths leave rows or bytes behind, and where personal data accumulates.

## 1. Inventory at a glance

Counts below are taken from the migrated schema, not from the migration text, so re-created
tables (for example `platform_email_tokens`, later renamed to `platform_account_tokens` and
dropped) are not double-counted.

| Object family | Count | Notes |
|---|---:|---|
| Migration files | 115 | `0001`–`0131`, with numbering gaps (`0102`, `0104`, `0113`, `0115`–`0129`) |
| D1 ordinary tables | 146 | all `STRICT` |
| D1 FTS5 virtual tables | 13 | plus 65 FTS shadow tables (`_config`, `_content`, `_data`, `_docsize`, `_idx`) |
| D1 views | 21 | derived only, no storage of their own |
| Explicit indexes | 175 | 344 including SQLite autoindexes and FTS shadow indexes |
| Triggers | 160 | audit/outbox, sequence allocation, cascade cleanup, FTS sync |
| R2 bucket bindings | 5 | `FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS` |
| Distinct R2 object families | 9 | 8 data families + the health probe, §4 |
| Cron entries | 44 | 31 module calls per tick + 13 interval-gated tasks |
| Tasks with a `platform_worker_jobs` row | 13 | the other 31 are invisible to the ledger |
| Retention variables read | 7 | §2.3 |

There is **no dedicated audit table, no retention metadata column on most tables, and no
per-tenant retention policy**. Retention is a fixed global window enforced by Cron sweeps or
by the row's own `expires_at_ms`.

### 1.1 Where the enforcement lives

| Layer | File | Role |
|---|---|---|
| Cron trigger | `crates/fullboard/worker/wrangler.toml` (`crons = ["* * * * *"]`) | one invocation per minute |
| Cron body | `src/events.rs` (`#[event(scheduled)] schedule`) | every-minute sweeps, then the gated matrix, then queue drains |
| Task ledger | `src/workers/ledger.rs`, migration `0119_worker_jobs.sql` | interval gate, last run, last error, cursor |
| Gated tasks | `src/workers/{maintenance,deletes,database,stats,certificates,mail}.rs` | bounded expiry and retention cleanup |
| R2 GC | `src/storage/gc.rs`, `src/compute_builds/objects.rs` | delete ledger to object deletion |
| Operator | `crates/fullboard/migration/src/ops.rs` (`maintenance`, `queue-*`, `stats-resources`) | local subset when Cron is not running |
| Backup | `docs/operations.md` §3 | D1 export and time travel, outside the Worker |

## 2. How retention is enforced

### 2.1 Two enforcement styles

1. **Self-expiring rows.** `expires_at_ms` on the row and a sweep that deletes
   `expires_at_ms < now`. Used for sessions, refresh nonces, auth attempts, devices, passkey
   and MFA challenges, OAuth2 flows/proofs, file tokens, project transfers (column exists, no
   sweep), list cache, filtered operator runs, presences, transaction TTL.
2. **Age-based retention.** A configured window measured from a creation or terminal
   timestamp. Used for outbox, event log, webhook deliveries, delivery plans, push ledger, site
   logs, function executions, usage events, migration exports.

### 2.2 Task matrix

Every-minute calls in `schedule()` (no ledger row, failures only in Worker logs):

| Sweep | Function | Batch per tick | Effective cap |
|---|---|---:|---:|
| Presence expiry and orphan holds | `presences::prune` | 500 × 3 statements | 2.16 M/day |
| Staged transaction batches | `transactions::operations::prune_expired` | unbounded | unbounded |
| Filtered operator runs | `records::prune_filtered_operators` | 32 runs | 46 k/day |
| List cache | `records::prune_list_cache` | 256 | 368 k/day |
| Webhook drain and prune | `webhooks::drain` | 5 sends / 20 s, unbounded delete | unbounded |
| Delivery announce | `messaging::dispatch::announce` | bounded | dispatch only |
| Push ledger | `dispatch::prune_push_ledger` | 500 | 720 k/day |
| MQTT state | `mqtt::prune` | unbounded | unbounded |
| Storage GC | `storage::collect_garbage` | 100 keys + 25 uploads | 144 k/day |
| Build objects GC | `compute_builds::objects::collect_garbage` | 100 × 2 buckets | 288 k/day |
| Messaging targets | `messaging::targets::prune_expired` | 100 users | 144 k/day |
| Auth attempts | `account::prune_attempts` | 1000 | 1.44 M/day |
| Auth devices | `account::prune_devices` | 500 | 720 k/day |
| Passkeys/challenges/tokens | `account::prune_passkeys` | 500 × 3 | 2.16 M/day |
| OAuth2 flows | `account::oauth2::prune` | unbounded | unbounded |
| OAuth2 login proofs | `account::prune_oauth2_proofs` | unbounded | unbounded |
| Revoked project sessions | `project::prune_sessions` | 500 | 720 k/day |
| Ephemeral project keys | `project::keys::prune` | 500 | 720 k/day |
| MFA mail, account-token mail, team mail | `mfa::send_pending_email`, `email_tokens::maintain`, `teams::send_pending_mail` | 16 mails each | 23 k/day each |
| MFA challenges | `account::mfa::prune` | 500 | 720 k/day |
| Custom hostname reconcile | `project::proxy::scheduled` | 24 hostnames | requires edge |
| Site request logs | `project::site_logs::prune` | 1000 | 1.44 M/day |
| Function executions | `project::function_executions::prune` | 1000 | 1.44 M/day |
| Function event payloads | `event_dispatch::prune` | 100 | 144 k/day |
| Recurring, function jobs, builds | `recurring::scheduled`, `jobs::scheduled`, `compute_builds::scheduled` | dispatch/work | not retention |

Interval-gated tasks, one row each in `platform_worker_jobs`:

| Task name | Interval | Function | Batch |
|---|---:|---|---:|
| `deletes.sessions` | 10 min | expired `platform_sessions` | 500 |
| `deletes.file_tokens` | 10 min | expired `platform_file_tokens` | 500 |
| `deletes.exports` | 1 h | staged migration exports in `default` bucket | 50 |
| `deletes.deployments` | 1 h | idle `waiting`/`building` deployments | 50 |
| `deletes.canceled_uploads` | 1 h | abandoned source upload rows | 50 |
| `database.transactions` | 10 min | expired transactions (cascades 11 journals) | 500 |
| `maintenance.outbox` | 10 min | dispatched outbox + event log, 7 d | 500 |
| `maintenance.refresh_nonces` | 10 min | expired refresh nonces | 500 |
| `maintenance.delivery_plans` | 1 h | terminal message plans, 7 d | 500 |
| `maintenance.usage_events` | 1 h | usage events, 180 d | 2000 |
| `certificates.hostnames` | 1 h | expired rules, stale leases, hostname orphans | 100 |
| `stats.resources` | 10 min | write resource gauges | 50 projects |
| `mail.backlog` | 1 day | report pending mail | census |

Two consequences follow from the shape of this matrix and are developed in §7 and §8:

- The **deletion ceiling** of every capped sweep is `batch × runs/day`. Several caps sit below
  plausible write volume (outbox 72 k/day, delivery plans 12 k/day), so a documented window
  like "7 days" is only true below that churn.
- **31 of 44 entries are not in `platform_worker_jobs`**: an operator can see `maintenance.outbox`
  succeed while `presences::prune` has failed every minute for a week.

### 2.3 Retention configuration coverage

| Variable | Read by | Default | Verdict |
|---|---|---:|---|
| `_APP_MAINTENANCE_RETENTION_EVENTS` | `workers/maintenance.rs` (`outbox`) | 7 d | used |
| `_APP_MAINTENANCE_RETENTION_DELIVERIES` | `workers/maintenance.rs` (`delivery_plans`) | 7 d | used |
| `_APP_MAINTENANCE_RETENTION_USAGE` | `workers/maintenance.rs` (`usage_events`) | 180 d | used |
| `_APP_MAINTENANCE_RETENTION_EXECUTION` | `project/function_executions.rs`, `project/site_logs.rs` | 14 d | used |
| `_APP_MAINTENANCE_RETENTION_EXPORTS` | `workers/deletes.rs` (`exports`) | 7 d, cap 30 d | used |
| `_APP_MAINTENANCE_RETENTION_RENDITION` | `videos/model.rs` | 12 h | used only to time out stuck renditions, not to delete |
| `_APP_STORAGE_UPLOAD_RETENTION` | `workers/deletes.rs` (`deployments`) | 7 d, cap 30 d | used |
| `_APP_MAINTENANCE_RETENTION_ABUSE` | — | 1 d in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_AUDIT` | — | 14 d in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_AUDIT_CONSOLE` | — | 6 months in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_CACHE` | — | 30 d in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_SCHEDULES` | — | 1 d in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_ALERTS` | — | 90 d in `.env` | **not read** |
| `_APP_MAINTENANCE_RETENTION_USAGE_TTL` | — | 180 in `.env` | **not read** (the Worker uses `…_USAGE` instead) |

Seven reference retention variables are dead on this target. An operator who sets the
documented Appwrite values (audit 14 days, alerts 90 days, schedules 1 day) gets **none** of
them, and the Worker silently keeps the data forever (§8 F-06, F-07, F-09 and §10).

### 2.4 Operator command coverage

`fullboard-migration maintenance <wrangler> <config> <state> [--batch N] [--retention-days N]`
(`crates/fullboard/migration/src/ops.rs::maintenance`) is a local subset, not a mirror:

| Covered by the operator | Covered only by Cron |
|---|---|
| sessions, refresh nonces, file tokens, account tokens, MFA challenges, passkey challenges/tokens, OAuth2 flows, uploading files, compute uploads, webhook deliveries, event log, outbox | presences, transactions, list cache, filtered operators, push ledger, MQTT, auth attempts, devices, unverified passkeys, OAuth2 login proofs, revoked sessions, ephemeral keys, site logs, function executions, function event payloads, delivery plans, usage events, messaging targets, migration exports, idle deployments, canceled uploads, **R2 object deletion** |

The command also reports `r2GcPending` counts but never deletes an object; `email_tokens` is a
dead step because migration `0027` renamed that table to `platform_account_tokens` and dropped
it. `queue-retry` resets `failed` webhook and VCS rows to `pending` without changing
`created_at_ms`, so a retried row still expires on its original schedule.

## 3. D1 inventory and retention matrix

Status legend: **bounded** = a scheduled sweep deletes it by expiry or age; **capped** =
bounded but the sweep's batch limits the daily volume; **unbounded** = only an API delete,
cascade or explicit statement removes it; **derived** = no independent storage.

### 3.1 Projects, console, teams

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_projects`, `platform_project_sequence` | project create | API delete (hard `DELETE`, `project.rs::delete_project`, `project/directory/write.rs::delete`), cascade | unbounded (root) |
| `platform_project_keys` | key create | ephemeral keys pruned every tick; project API keys live until project delete | mixed |
| `platform_project_transfers` | transfer create | API delete on completion/cancel; `expires_at` column but **no TTL sweep** | unbounded |
| `platform_schedules` | console schedule create | project cascade only; **no delete when the function/message is deleted** | unbounded, leaks `data` |
| `platform_project_oauth2` | project OAuth config | project cascade | unbounded |
| `platform_client_registrations` | platform create | project cascade | unbounded |
| `platform_teams`, `platform_memberships`, `platform_team_sequences`, `platform_team_photos` | team/member create | user/team/project cascade | unbounded |
| `platform_team_invite_mail` | invite send | membership cascade only; **`sent` rows keep destination and body** | unbounded |
| `platform_users`, `platform_user_photos`, `platform_mfa`, `platform_identities` | user create, MFA enrol, identity link | user/project cascade | unbounded |
| `platform_legacy_identity_emails` | imported identity e-mail | user cascade; no prune | unbounded |
| `platform_projects_search`, `platform_users_search`, `platform_teams_search`, `platform_memberships_search` | one row per parent | AFTER DELETE triggers on parent | derived |
| `platform_users_search_terms`, `platform_team_role_grants`, `platform_registered_hosts`, `platform_identity_emails` (views) | — | — | derived |

### 3.2 Sessions, tokens, challenges

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_sessions` | login | `deletes.sessions` 10 min (500); `project::prune_sessions` for project invalidation; cascade on user | capped |
| `platform_session_refresh` | token refresh | `maintenance.refresh_nonces` 10 min (500); cascade on session | capped |
| `platform_jwt_session_owners` | **one row per session ever** | none — kept on purpose so an old token cannot be reused in another project | unbounded |
| `platform_account_tokens` | recovery/verification/login token | `email_tokens::maintain` every tick (500); contact/password triggers | bounded |
| `platform_auth_attempts` | rate-limited subject | `account::prune_attempts` every tick (1000) | bounded |
| `platform_auth_devices` | device login | `account::prune_devices` every tick (500) | bounded |
| `platform_passkeys`, `platform_passkey_handles`, `platform_passkey_challenges`, `platform_passkey_tokens` | passkey ceremony | `account::prune_passkeys` every tick (3 × 500); unverified passkeys retire after 5 min | bounded (verified credentials live on) |
| `platform_mfa`, `platform_mfa_challenges` | MFA enrol/challenge | `account::mfa::prune` every tick (500 challenges); `platform_mfa` lives until user delete | mixed |
| `platform_oauth2_flows`, `platform_oauth2_login_proofs` | OAuth login start/callback | `account::oauth2::prune`, `prune_oauth2_proofs` every tick, **no batch limit** | bounded |
| `platform_oidc_jwks` | one row per IdP URL | none | unbounded by design |
| `platform_login_proofs` (view over account tokens + passkey tokens) | — | inherits both sweeps | derived |

### 3.3 Data records, transactions, outbox, realtime

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_database_catalog`, `platform_collection_catalog`, `platform_collection_schema`, `platform_data_records`, `platform_record_sequences`, `platform_catalog_sequences` | record/catalog write | database → collection → record cascade; project cascade | unbounded (tenant data) |
| `platform_record_import_parts` | migration import fragment | collection cascade only; **no age column** | unbounded |
| `platform_record_relations` | every relation edge | explicit deletes in record/catalog paths; since `0131` it is `STRICT` with project/collection/record foreign keys and `ON DELETE CASCADE`; no age retention | unbounded (tenant data, correct cascade) |
| `platform_record_search` (FTS5) | one row per indexed record | delete triggers on record/collection | derived |
| `platform_transactions`, `platform_transaction_operations`, `platform_transaction_baselines`, `platform_transaction_views`, `platform_transaction_patches`, `platform_transaction_upsert_inputs`, `platform_transaction_upsert_resolved_inputs`, `platform_transaction_upsert_specs`, `platform_transaction_numeric_specs`, `platform_transaction_operator_fences`, `platform_transaction_relations`, `platform_transaction_nested_specs` | transaction create | `database.transactions` 10 min (500) after TTL + 60 s; cascade | capped |
| `platform_record_batch`, `platform_record_delete_plan` | per batch/delete request | deleted by the request/commit/rollback; **no age, no sweep** | leak on crash |
| `platform_record_operator_runs`, `platform_record_operator_rows` | filtered operator query | `records::prune_filtered_operators` every tick (32 runs; rows cascade) | bounded |
| `platform_outbox` | **every mutation** | `maintenance.outbox` 10 min (500) / 7 d after dispatch, skips rows with function payloads; `id` is `AUTOINCREMENT` since `0130` | capped |
| `platform_event_log` | every dispatched event | deleted with its outbox row | capped |
| `platform_realtime_acl` | every realtime event | cascade from `platform_outbox` delete | capped |
| `platform_function_event_origins` | every event insert | trigger deletes it when `dispatched_at` is set | bounded |
| `platform_function_event_payloads` | event routed to a function | `event_dispatch::prune` every tick (100) once dispatched and no job | bounded |
| `platform_list_cache` | distinct list query/TTL | `records::prune_list_cache` every tick (256) | bounded |
| `platform_presences`, `platform_presence_holds` | one presence per connected user, one hold per socket | `presences::prune` every tick (3 × 500), plus user-disable trigger and orphaned realtime sweep | bounded |

### 3.4 Storage

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_storage_buckets`, `platform_storage_files`, `platform_storage_parts` | upload/file create | API delete, bucket/project cascade; `uploading` rows past `reserved_until_ms` swept every tick; **`ready` rows never expire** | unbounded (ready) |
| `platform_storage_gc` | every file delete | `storage::collect_garbage` every tick (100 keys) | capped |
| `platform_storage_upload_gc` | every aborted multipart upload | `storage::collect_garbage` every tick (25 uploads) | capped |
| `platform_file_tokens` | file token issue | `deletes.file_tokens` 10 min (500); `ON DELETE SET NULL` when the file goes | capped |

### 3.5 Compute, functions, sites

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_sequences`, `platform_compute_deployment_sequences` | deployment create | API delete, resource/project cascade; stuck `waiting`/`building` rows are failed (not deleted) after `_APP_STORAGE_UPLOAD_RETENTION` | unbounded |
| `platform_compute_variables` | variable create | API delete, resource/project cascade | unbounded |
| `platform_compute_uploads`, `platform_compute_upload_parts`, `platform_compute_build_intents` | source upload | `deletes.deployments` + `deletes.canceled_uploads` (50/h each); part delete trigger queues `storage_gc` | capped |
| `platform_compute_worker_bundles` | successful build | deployment/resource cascade; bundle object tracked in `platform_compute_build_objects` | bounded (row) |
| `platform_compute_build_objects` | every build artifact | `compute_builds::objects::collect_garbage` every tick (100 per bucket) | capped |
| `platform_compute_archives`, `platform_compute_archive_parts` | source/output archive | deployment cascade + part trigger queues `storage_gc` | bounded |
| `platform_function_executions` | **every execution** | 14 d, 1000/tick, skips rows with a live job | capped |
| `platform_function_jobs` | every execution | deleted on finish; cascade from execution | bounded |
| `platform_function_input_gc` | execution input staging | deleted by `cleanup_input`; **no sweep, no FK** | leaks |
| `platform_function_schedules` | function schedule | trigger keeps it aligned; cascade from resource | bounded |
| `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications` | every static site build | deployment cascade; R2 keys tracked in `platform_compute_build_objects` | bounded |
| `platform_site_logs` | every static site request | 14 d, 1000/tick; cascade from the site resource | capped |
| `platform_compute_search` (FTS5), `platform_compute_search_terms` (view) | one row per function/site | delete triggers | derived |

### 3.6 Messaging and MQTT

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_messaging_topics`, `platform_messaging_subscribers`, `platform_messaging_sequences`, `platform_messaging_provider_catalog`, `platform_messaging_provider_sequences` | topic/subscriber/provider create | API delete, user/project cascade | unbounded |
| `platform_messaging_messages`, `platform_messaging_message_sequences`, `platform_messaging_message_search` | **every message sent** | API delete only; **no retention** | unbounded |
| `platform_messaging_delivery_plans`, `platform_messaging_delivery_recipients`, `platform_messaging_delivery_mqtt_users` | every message × recipient | `maintenance.delivery_plans` 1 h (500) / 7 d after terminal status | capped (12 k/day) |
| `platform_messaging_push_ledger`, `platform_messaging_mqtt_publications` | every push delivery | `dispatch::prune_push_ledger` every tick (500) / 7 d; topic delete cascade | bounded |
| `platform_messaging_target_sequences`, `platform_messaging_target_sessions` | target registry | user/session cascade; expired targets rewritten out of `account_profile` every tick | bounded |
| `platform_messaging_targets`, `platform_messaging_topic_models`, `platform_messaging_subscriber_models` (views) | — | derived from `platform_users.account_profile.targets` and topic rows | derived |
| `platform_mqtt_connections`, `platform_mqtt_rates`, `platform_mqtt_cursors` | MQTT connect/subscribe | `mqtt::prune` every tick: connection expiry, rates > 2 min, cursors > 7 d | bounded |

### 3.7 Webhooks

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_webhooks` | webhook create | API delete, project cascade | unbounded |
| `platform_webhook_deliveries` | **every outbox event × enabled webhook** | `webhooks::drain` → `prune` every tick: terminal 7 d, `pending`/`sending` 30 d; cascade from outbox/webhook | bounded, statement unbounded |

### 3.8 Videos

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_videos`, `platform_video_sequences`, `platform_video_profiles`, `platform_video_renditions`, `platform_video_rendition_segments`, `platform_video_captions`, `platform_video_caption_segments`, `platform_video_timelines` | video/rendition/caption create | API delete, project cascade; no age retention; `_APP_MAINTENANCE_RETENTION_RENDITION` only releases a stuck status guard | unbounded |

The delete route removes the rows only. The artifacts under `videos/{projectId}/...` are not
written to `platform_storage_gc` and have no ledger of their own (§4, F-04).

### 3.9 Migrations

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_migrations` | every `POST /v1/migrations/*` | API delete only; no retention | unbounded |

Export bytes are handled separately: `deletes.exports` deletes ready `fullboard/migrations/`
files after 7 days, and the file trigger queues the R2 key.

### 3.10 Reviews, reports, insights

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_review_installations`, `platform_review_sequences`, `platform_review_repositories`, `platform_review_reviews`, `platform_review_findings`, `platform_review_learnings`, `platform_review_events`, `platform_review_usage` | every review run, finding and token counter | API delete for learning/repository; project cascade; **no retention** | unbounded |
| `platform_reports`, `platform_insights` | report/insight import | API delete for report; project cascade; no retention | unbounded |
| `platform_review_repository_catalog`, `platform_review_catalog`, `platform_review_event_catalog`, `platform_review_learning_catalog`, `platform_report_catalog`, `platform_insight_catalog` (views) | — | — | derived |

### 3.11 Notifications, monitors, alerts, usage

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_notifications` | imported notification per alert/event | **none**: no Worker insert, no delete route, no sweep | unbounded |
| `platform_monitors`, `platform_monitor_sequences` | monitor create | API delete, project cascade | unbounded |
| `platform_monitor_alerts` | every monitor firing | **none**: resolved alerts survive monitor deletion by design | unbounded |
| `platform_monitor_probe_signals`, `platform_monitor_usage_metrics` | probe/sample (no writer in this tree) | none | unbounded if written |
| `platform_usage_events` | usage pipeline (no writer in this tree) | `maintenance.usage_events` 1 h (2000) / 180 d | capped |
| `platform_usage_gauges` | `stats.resources` on every changed value | **none**, kept by design | unbounded |
| `platform_monitor_search`, `platform_monitor_alert_search` (FTS5); `platform_monitor_search_terms`, `platform_monitor_alert_search_terms` (views) | derived | delete triggers | derived |

### 3.12 VCS

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_vcs_installations`, `platform_vcs_repositories`, `platform_vcs_detections` | connect/install | API delete, project cascade | unbounded |
| `platform_vcs_pkce` | every OAuth authorize start | deleted only when redeemed; **abandoned rows never expire** | unbounded |
| `platform_vcs_state_locks` | every OAuth callback / installation receipt | **none** | unbounded |
| `platform_vcs_jobs` | **every VCS webhook delivery** | **none — insert-only, no reader, no consumer, no prune** | unbounded |

### 3.13 Proxy, scratch, ledgers

| Table(s) | Growth driver | Current cleanup | Status |
|---|---|---|---|
| `platform_proxy_rules`, `platform_proxy_rules_search` | custom hostname rule | API delete, project cascade; FTS delete triggers | bounded by tenant |
| `platform_proxy_hostnames` | hostname provision | deleted after edge deletion, or by `certificates::maintain` only when it never reached the edge | unbounded without an edge |
| `platform_schema_jobs` | schema mutation | deleted by `schema_writes/jobs.rs` when the change settles, and on database/collection delete; **no age sweep** | bounded if the queue runs |
| `platform_worker_jobs` | one row per task | never pruned (migration `0119`) | bounded by design |
| `platform_record_sequences`, `platform_team_sequences`, `platform_compute_sequences`, `platform_messaging_sequences`, `platform_messaging_provider_sequences`, `platform_messaging_message_sequences`, `platform_messaging_target_sequences`, `platform_review_sequences`, `platform_monitor_sequences`, `platform_project_sequence`, `platform_user_sequences`, `platform_catalog_sequences` | monotonic counter per scope | never pruned, intentionally permanent | bounded |
| `platform_compute_variable_views`, `platform_function_schedule_config`, `platform_proxy_rule_views`, `platform_proxy_hostname_reservations` (views) | — | — | derived |

## 4. R2 object families and orphan handling

Deletion is **ledger-driven**: a D1 row names the key, a trigger or code inserts it into
`platform_storage_gc` / `platform_compute_build_objects`, and a Cron sweep deletes the object
then the ledger row. Nothing lists a bucket, so any key that never reaches a ledger is
invisible forever.

| Bucket | Object family / key | Written by | Deletion ledger | Orphan risk |
|---|---|---|---|---|
| `FILES` | Storage files `fullboard/files/{token}` | `storage/files/upload.rs`, `storage/files/multipart.rs`, `s3.rs` | `platform_storage_file_cleanup` trigger → `storage_gc` | low; batch 100/tick |
| `FILES` | S3 objects `fullboard/files/{token}` | `s3.rs` | explicit `storage_gc` insert | low |
| `FILES` | Migration exports `fullboard/migrations/{id}` | `migrations/transfer.rs` | `deletes.exports` → trigger → `storage_gc` | low |
| `FILES` | Compute source `compute-source/{id}` | `project/compute/{uploads,duplicates,remote}.rs` | part delete trigger → `storage_gc` | low |
| `FILES` | Video artifacts `videos/{projectId}/...` | imported / video routes | **none** | **high** — delete leaves every rendition, segment, caption, thumbnail and sprite |
| `FILES` (fallback) | Avatar photos `_photos/{userId}/{photo}`, `_photos_teams/{teamId}/{photo}` | `avatars/photo.rs` | best-effort delete in the route | **high** — admin user/team delete and project delete leave the object |
| `FUNCTIONS` | Execution input `function-execution-inputs/{project}/{execution}.json` | `project/function_executions/jobs.rs` | best-effort `cleanup_input` | **high** — a failed cleanup or project delete leaves the object; no ledger, no retry |
| `SITES` | Static assets `site-deployments/{project}/{site}/{deployment}/{asset_set}/{path}` | `compute_builds/artifacts.rs` | `platform_compute_build_objects` → `objects::collect_garbage` | low |
| `BUILDS` | Worker bundles `worker-deployments/{project}/{kind}/{resource}/{deployment}/{sha}.json` | `compute_builds/artifacts.rs` | `platform_compute_build_objects` → `objects::collect_garbage` | low |
| any | Health probe `.fullboard/health/{binding}/...` | `health.rs` | probe deletes its key | low (crash leaves one key) |

Throughput ceilings: 100 storage keys + 25 multipart aborts + 2 × 100 build objects per
minute, i.e. 144 k + 288 k object deletions/day. A bulk deletion (project delete, bucket
delete, deployment cleanup) queues faster than the sweep drains but does eventually catch up
unless the Cron stops.

## 5. Privacy and data-minimization findings

### 5.1 Personal data in the event journal

`platform_outbox.payload` is the public model of the mutation and is copied to
`platform_webhook_deliveries.payload` and `platform_function_event_payloads.body`:

| Event | Payload content |
|---|---|
| `users.*.create`, `users.*.update*`, `users.*.delete` | whole `account_profile`: name, e-mail, phone, preferences and `targets` (push provider identifiers/device tokens) |
| `users.*.sessions.*.create` | session model: client IP (`ip`), `countryCode`, provider, provider UID, factors |
| `*.sessions.*.update` | same session model with secret/provider tokens removed |
| `row.*` / `document.*` | record body, including attributes decrypted by `transactions/effects.rs::reveal_events` |
| `file.*`, `presence.*` | file metadata, presence state |

The outbox is therefore a **7-day copy of user profile and client-IP data, fanned out to
webhooks and function payloads**. `reveal_events` rewrites encrypted attributes back to
plaintext in the outbox after commit, so field-level encryption protects the record row but
not the event journal.

### 5.2 Client IP and request metadata

- `platform_site_logs.response` stores `requestPath` and an `x-appwrite-client-ip` request
  header (set from `CF-Connecting-IP`), retained 14 days and readable through the Logs API.
- `platform_sessions.response` stores `ip` and `countryCode` for the session lifetime.
- `platform_auth_devices` stores `ip` and `User-Agent` until device expiry.
- Function execution `response.logs` / `errors` are user-controlled output retained 14 days.

### 5.3 Deletion versus erasure

- **User delete writes the profile into the audit event.** `account/lifecycle.rs::delete` and
  `account/users.rs::delete` insert `account_profile` into `platform_outbox` in the same batch
  as the delete, so an erasure request removes the row and *adds* a 7-day copy of the profile
  (and a webhook/function fan-out). `account/users.rs::delete` keeps the same behaviour for the
  admin route.
- **Project delete destroys the audit trail** by blanking `project_id`, `actor_id`, `event`,
  `audit_event`, `audit_resource` and `payload` (`platform_project_catalog_delete` trigger),
  then lets the 7-day sweep remove the rows. There is no forensic record that a project was
  deleted.
- **D1 time travel and logical backups** hold pre-deletion rows outside the Worker
  (`docs/operations.md` §3; the local snapshot harness is `docs/backup-restore.md`). An erasure
  claim is false until those copies age out; this document assumes the operator's backup
  retention is the outer bound.

### 5.4 Secrets at rest

Credentials, provider tokens, SMTP passwords, webhook secrets, project keys, TOTP seeds and
identity credentials are sealed with the instance key (`auth_secrets::seal`) before storage;
the session route strips `secret`, `providerAccessToken` and `providerRefreshToken` on read.
No password, API key or provider token is stored in clear, with one exception: the VCS PKCE
verifier (`platform_vcs_pkce.verifier`, see F-11). Sealed ciphertext otherwise inherits the
row's retention: a `platform_vcs_installations` token or `platform_webhooks.secret` lives until
the row is deleted, with no rotation-driven expiry.

## 6. Deletion paths that leave data behind

| Trigger | Leaves behind | Evidence |
|---|---|---|
| Project delete | 14 ordinary tables are not reached by FK cascade: `platform_outbox` (blanked, 7 d), `platform_event_log` and `platform_realtime_acl` (go with the outbox after 7 d), `platform_compute_build_objects`, `platform_storage_gc`, `platform_storage_upload_gc` (global ledgers, swept by GC), `platform_function_input_gc`, `platform_jwt_session_owners`, `platform_oidc_jwks`, `platform_project_sequence`, `platform_proxy_hostnames`, `platform_record_batch`, `platform_record_delete_plan`, `platform_worker_jobs` | `PRAGMA foreign_key_list` reachability over all 146 tables: 132 deleted, 14 not |
| Project delete | `platform_notifications` rows whose `target_project_id` names the deleted project (owner is `console`) | `platform_notifications.project_id` FK is the console tenant only |
| Project delete | R2 video artifacts and avatar photos (rows cascade, bytes have no ledger) | §4 |
| Project delete | `platform_proxy_hostnames` rows until an edge reconciles them | `project/proxy/jobs.rs` returns early without `Edge` |
| User delete | avatar R2 object (`_photos/...`), outbox profile copy, `platform_jwt_session_owners` row | `avatars/photo.rs`, `account/lifecycle.rs` |
| Team delete | team avatar R2 object | `avatars/photo.rs` |
| File delete | nothing in D1; the object is queued, but `storage_gc` only runs while Cron does | `platform_storage_file_cleanup` |
| Deployment delete | object deletion waits for the sweep (100/bucket/min); an object written before its `platform_compute_build_objects` row existed is invisible | `compute_builds/objects.rs`, part triggers |
| Message delete | `platform_schedules` row for the message keeps `data` (message JSON) | `project/directory/schedules.rs` inserts, nothing deletes |
| Function/resource delete | `platform_function_input_gc` and R2 execution input for an in-flight job | `cleanup_input` best-effort |
| Monitor delete | `platform_monitor_alerts` rows (by design), search rows are kept in sync | `alerts.rs::delete` |
| Crash mid-request | `platform_record_batch`, `platform_record_delete_plan` rows with record JSON | scratch tables with no age or project key |
| Migration import failure | `platform_record_import_parts` fragments (no age) | migration `0009` |

## 7. Growth drivers and deletion ceilings

The sweep caps are the real retention limit. At the stated cap, the table grows without bound
even though the code says "7 days".

| Sweep | Batch × runs/day | Ceiling/day | Plausible driver that exceeds it |
|---|---:|---:|---|
| `maintenance.outbox` | 500 × 144 | **72,000 events** | any project above ~72 k writes/day |
| `maintenance.delivery_plans` | 500 × 24 | **12,000 messages** | a newsletter to >12 k recipients/day |
| `maintenance.refresh_nonces` | 500 × 144 | 72,000 refreshes | large session fleet |
| `database.transactions` | 500 × 144 | 72,000 transactions | bulk import jobs |
| `deletes.sessions` | 500 × 144 | 72,000 sessions | consumer app logins |
| `deletes.file_tokens` | 500 × 144 | 72,000 tokens | signed-URL-heavy clients |
| `deletes.exports` / `deletes.deployments` / `deletes.canceled_uploads` | 50 × 24 | 1,200 | large migration or CI fleet |
| `maintenance.usage_events` | 2000 × 24 | 48,000 points | metrics pipeline |
| `storage::collect_garbage` | 100 × 1440 | 144,000 keys | bulk delete or project offboarding |
| `compute_builds::objects::collect_garbage` | 100 × 2 × 1440 | 288,000 objects | deployment churn |
| `records::prune_list_cache` | 256 × 1440 | 368,640 rows | read-heavy API |
| `project::site_logs::prune` | 1000 × 1440 | 1.44 M logs | static site traffic |
| `project::function_executions::prune` | 1000 × 1440 | 1.44 M executions | function-heavy project |
| `dispatch::prune_push_ledger` | 500 × 1440 | 720,000 deliveries | push campaign |
| `event_dispatch::prune` | 100 × 1440 | 144,000 payloads | event-driven functions |

Growth drivers by domain, for capacity planning:

| Domain | Driver | Multiplier |
|---|---|---|
| Outbox, event log, realtime ACL, webhook deliveries | every mutation | × 1, × webhooks for deliveries |
| Function executions / site logs | every invocation / request | × 1 |
| Session family | every login and refresh | × 2–3 rows |
| Messaging | every message, recipient, push | × recipients |
| Storage / compute | every upload, deployment, build object | × parts |
| Usage | every changed gauge, every event | × metrics |
| Reviews / VCS | every pull request, webhook, review run | × findings/tokens |
| Monitors | every probe/alert | × interval |

## 8. Findings

Each finding lists the object, the growth driver, the cleanup that exists today, the impact,
and the fix. Fixes are recommendations only; nothing in this audit changes code.

### F-01 — Outbox retention is rate-capped below write volume

| | |
|---|---|
| Table/object | `platform_outbox`, `platform_event_log`, `platform_realtime_acl` |
| Growth driver | one row per mutation (record, file, session, user, compute, messaging, VCS), plus one `platform_webhook_deliveries` row per enabled webhook |
| Current cleanup | `maintenance.outbox` every 10 min, `LIMIT 500`, 7 days after dispatch |
| Impact | Ceiling 72,000 events/day. Above that the "7-day" journal grows without bound: D1 size and latency, longer realtime replay scans, slower backup, higher cost. The id-reuse hazard on an emptied table is fixed by `0130` (`AUTOINCREMENT`), so only the throughput cap remains. |
| Fix | Delete in time order with a larger or adaptive batch (e.g. a size-based budget per tick) and alarm on `platform_worker_jobs.observed` staying at the batch cap. |

### F-02 — `platform_vcs_jobs` is a write-only payload store

| | |
|---|---|
| Table/object | `platform_vcs_jobs` |
| Growth driver | every VCS webhook (`vcs.rs` inserts one row per linked resource with the full provider `payload`) |
| Current cleanup | none: no reader, no consumer, no delete, no prune |
| Impact | Unbounded growth of provider webhook payloads (repository metadata, PR/commit fields, actor logins). No code path can ever drain it, so it is a permanent PII store and a D1-size time bomb. |
| Fix | Either implement the consumer the migration comment promises, or stop inserting and add a 30-day prune keyed on `created_at`; add an index on `created_at` for the sweep. |

### F-03 — Sent messages and their content never expire

| | |
|---|---|
| Table/object | `platform_messaging_messages`, `platform_messaging_message_search`, `platform_messaging_message_sequences` |
| Growth driver | every e-mail/SMS/push message, including scheduled and draft messages |
| Current cleanup | API delete only; delivery plans/recipients expire 7 days after the terminal status |
| Impact | Message `data` (subject, body, HTML, SMS text, push payload) and the `topics`/`users`/`targets` id lists live forever. The FTS index keeps a second copy of the search terms, including subject/content/title. A project that sends daily keeps every message ever sent, including the content of notifications that referenced since-deleted users or topics. |
| Fix | Add a per-message retention (e.g. 30 days after `delivered_at`/terminal status) for `sent`/`failed`, keep `scheduled`/`draft`, and prune the FTS row through the existing trigger. Make it configurable, not a hard-coded constant. |

### F-04 — Video artifacts have no R2 garbage collection

| | |
|---|---|
| Table/object | `platform_videos` + 7 child tables; R2 `FILES` `videos/{projectId}/...` |
| Growth driver | every video import, rendition, caption, timeline, thumbnail, sprite and segment |
| Current cleanup | rows cascade on video/project delete; bytes have no ledger |
| Impact | Deleting a video (or a project) removes the manifest but leaves every artifact in R2 permanently. There is no listing sweep to notice. Storage cost grows monotonically with every video ever uploaded. |
| Fix | Record artifact keys at write time in `platform_storage_gc` (or a video-specific ledger) and queue them from a delete trigger; add a one-off reconciliation that lists `videos/` prefixes and removes keys with no row. |

### F-05 — Personal data and decrypted fields are copied into the event journal

| | |
|---|---|
| Table/object | `platform_outbox.payload` → `platform_webhook_deliveries.payload`, `platform_function_event_payloads.body` |
| Growth driver | user create/update/delete (full profile with e-mail, phone, push targets), session create (IP, country), record writes (decrypted encrypted attributes) |
| Current cleanup | 7 days (outbox, webhook), after dispatch (function payload) |
| Impact | A 7-day plaintext copy of profile and client-IP data outside the tables that own it. Webhooks send it to third-party URLs; functions receive it as event bodies. Encrypted record attributes are decrypted into the outbox by `reveal_events`, defeating field-level encryption for the journal. |
| Fix | Build event payloads from an allow-list of fields per audit event (e-mail/phone/targets/IP are not needed by realtime consumers), keep only ids in the journal for `*.delete`, and either omit decrypted fields from the outbox or keep them sealed and reveal per-consumer. |

### F-06 — No audit trail beyond the 7-day outbox; project delete erases it

| | |
|---|---|
| Table/object | `platform_outbox` (`audit_event`, `audit_resource`) |
| Growth driver | every mutation |
| Current cleanup | 7 days, then deleted; project delete blanks all rows immediately |
| Impact | The reference expects 14 days (`_APP_MAINTENANCE_RETENTION_AUDIT`) and 6 months for console audit (`…_AUDIT_CONSOLE`); the Worker reads neither. There is no `/v1/audit` read path and no external sink, so security investigations older than a week have no evidence, and a project deletion leaves no record at all. |
| Fix | Decide the audit contract: either add an append-only audit table/stream with its own retention (and an export path), or document that audit equals the 7-day outbox. Never blank audit rows on project delete without an external copy; at minimum keep `{projectId, actorId, action, timestamp}` after erasure. |

### F-07 — `platform_schedules.data` outlives its resource

| | |
|---|---|
| Table/object | `platform_schedules` |
| Growth driver | every scheduled function/execution/message created from the console |
| Current cleanup | none; no FK to the resource, no delete on resource deletion, no TTL |
| Impact | Deleting a message or function leaves its schedule row, including `data` (message content or function input). The row is returned by the schedule API and is scoped only by `project_id`. |
| Fix | Add a delete trigger on `platform_compute_resources` and `platform_messaging_messages` (or a periodic reconciliation that drops rows whose `resource_id` no longer resolves), and prune inactive rows after `_APP_MAINTENANCE_RETENTION_SCHEDULES` (currently 1 day and unread). |

### F-08 — Notifications have no retention and outlive the project they describe

| | |
|---|---|
| Table/object | `platform_notifications` |
| Growth driver | every imported notification (alert, usage, billing) |
| Current cleanup | none: no Worker insert, no delete route, no sweep |
| Impact | `title`, `body`, `recipient_hash` and permission JSON stay forever. `project_id` is the console tenant, so deleting the target project does not cascade; the rows keep pointing at a project that no longer exists. |
| Fix | Add a retention window per channel (e.g. 90 days read, 30 days unread), a delete route, and a cascade or periodic cleanup keyed on `target_project_id` when the target project is gone. |

### F-09 — Reviews, reports and insights are kept forever

| | |
|---|---|
| Table/object | `platform_review_*` (8 tables), `platform_reports`, `platform_insights` |
| Growth driver | every pull request, review run, finding, event, token counter, report and insight |
| Current cleanup | API delete for learning/repository/report; project cascade; no age retention |
| Impact | Source-code excerpts (`platform_review_findings.path`, `body`, `suggestion`), PR author identity, review summaries and AI token counters accumulate indefinitely. `platform_review_usage` is a token-usage series with no window, so usage queries scan unbounded data. |
| Fix | Add retention by class: findings/events 90 days after the review closes, usage 13 months (billing), reports/insights 90 days or until the next report, learnings until deleted. Batch the deletion and index the timestamp used. |

### F-10 — `platform_jwt_session_owners` grows one row per login forever

| | |
|---|---|
| Table/object | `platform_jwt_session_owners` |
| Growth driver | every session ever created (trigger on `platform_sessions` insert) |
| Current cleanup | none, deliberately, so a deleted session's JWT cannot become valid in another project |
| Impact | Linear in total logins, never deleted, no project FK (intentional, but it means project deletion also leaves the rows). For a consumer app this is the largest table after the outbox. |
| Fix | Keep the security property but bound the row: store `(session_id → project_id)` only while a JWT could still be valid (max token lifetime + clock skew), then delete. If the id is a random 128-bit value, the reuse window is the token TTL, not eternity. |

### F-11 — Abandoned OAuth state is never collected

| | |
|---|---|
| Table/object | `platform_vcs_pkce`, `platform_vcs_state_locks` |
| Growth driver | every OAuth authorize start and every callback/receipt |
| Current cleanup | PKCE deleted only on redemption; state locks never deleted |
| Impact | A user who opens the connect flow and abandons it leaves a verifier forever; every callback leaves a lock. The verifier is stored in clear (`vcs.rs::store_pkce`), not sealed, and has no expiry, so abandoned rows keep usable PKCE material. |
| Fix | Add `expires_at` to PKCE (authorize TTL, e.g. 10 minutes) and prune; prune state locks after the replay window (e.g. 24 hours). Seal the verifier like the other OAuth secrets. |

### F-12 — R2 orphan handling is ledger-only, and two families never enter a ledger

| | |
|---|---|
| Table/object | `platform_storage_gc`, `platform_storage_upload_gc`, `platform_compute_build_objects`; `FUNCTIONS` inputs; `AVATARS` photos |
| Growth driver | delete churn, failed uploads, failed function cleanup, admin deletes |
| Current cleanup | 100 storage keys + 25 aborts + 200 build objects per minute; best-effort deletes elsewhere |
| Impact | Every key not recorded in a ledger is unreachable garbage. Function inputs and avatar photos are never recorded, so a project delete, a crashed job or an admin delete leaks bytes with no way to find them (no `list` call on any bucket). |
| Fix | Register every object in a ledger before/with its write (including avatars and function inputs), and add a low-frequency reconciliation job that lists each prefix and deletes keys older than a grace period with no row. |

### F-13 — Orphan custom hostnames need an edge configuration

| | |
|---|---|
| Table/object | `platform_proxy_hostnames` |
| Growth driver | every custom hostname provisioned or reserved |
| Current cleanup | `project/proxy/jobs.rs` deletes after the edge confirms; `certificates::maintain` deletes only rows that never reached the edge |
| Impact | Without `APP_PROXY_ZONE_ID`/edge credentials the reconciliation returns immediately; a row with `provider_id` or `create_started_ms` set and no rule stays forever. `certificates::maintain` logs the backlog but cannot delete it. Domains and project ids accumulate, and the reservation view keeps blocking reuse. |
| Fix | Add an operator command that marks a hostname abandoned after N days with no edge, and a documented manual path to release the reservation; alarm on the logged backlog. |

### F-14 — Usage gauges and monitor series never expire

| | |
|---|---|
| Table/object | `platform_usage_gauges`, `platform_monitor_usage_metrics`, `platform_monitor_probe_signals` |
| Growth driver | `stats.resources` writes a gauge whenever the newest value changes (per project, per metric); monitor probes write one row per sample if a writer lands |
| Current cleanup | none for gauges (kept by design); none for monitor series |
| Impact | A gauge series grows with change frequency, not time, so a busy project produces an unbounded step series; the `/v1/usage` aggregation scans it. Monitor series would grow at probe interval and are not pruned. |
| Fix | Downsample gauges after 30 days (daily roll-up) and delete raw points after 180 days, matching `platform_usage_events`; add the same window to monitor series and signals. |

### F-15 — Project delete leaves scratch rows and function input staging

| | |
|---|---|
| Table/object | `platform_record_batch`, `platform_record_delete_plan`, `platform_function_input_gc` |
| Growth driver | per-request scratch rows; function input staging |
| Current cleanup | explicit statements in normal paths; no FK to projects for the scratch tables, no age on any of the three |
| Impact | A crash between staging and cleanup keeps record JSON in `platform_record_batch`/`platform_record_delete_plan` forever; project delete leaves `platform_function_input_gc` rows (and their `FUNCTIONS` object, §4). `platform_record_relations` no longer belongs here: `0131` rebuilt it `STRICT` with project/collection/record cascades. |
| Fix | Add an age column and a sweep (or a project-delete hook) for the two scratch tables, and a `project_id` FK with `ON DELETE CASCADE` for `platform_function_input_gc`. |

### F-16 — Webhook prune is an unbounded single statement

| | |
|---|---|
| Table/object | `platform_webhook_deliveries` |
| Growth driver | every outbox event × enabled webhook |
| Current cleanup | `prune` deletes all terminal rows older than 7 days and all pending rows older than 30 days in one statement |
| Impact | Every other sweep is batched to stay inside D1 statement limits; this one is not. After a long Cron outage or a webhook storm the delete can exceed D1 limits, fail, and never make progress because it retries the same oversized statement. |
| Fix | Batch both deletes (`ORDER BY created_at_ms LIMIT 500`) and record the count in the ledger. |

### F-17 — Project deletion loses the tenant but not the console notification

| | |
|---|---|
| Table/object | `platform_notifications` (console-owned), `platform_project_transfers` |
| Growth driver | every project transfer and notification |
| Current cleanup | transfer rows deleted on completion; notifications never |
| Impact | Transfer rows that are never accepted keep `secret`, sender/recipient team ids and `expires_at` past their useful life (no TTL sweep). Notifications keep `target_project_id` and `target_project_sequence` for a project that no longer exists. |
| Fix | Prune transfers after `expires_at` + grace (1 day is enough), and clean notifications by `target_project_id` on project delete. |

### F-18 — Migration job rows retain source/destination configuration

| | |
|---|---|
| Table/object | `platform_migrations` |
| Growth driver | every migration job (provider import, file transfer, archive import) |
| Current cleanup | API delete only |
| Impact | `response` keeps the job model, `stage`, `source`, `destination`, resource ids and error text. There is no credential by design, but the rows still describe tenant data movement and are never expired. |
| Fix | Add a retention (e.g. 30 days after a terminal status) and a batched sweep; keep failed jobs longer only if an operator explicitly retries. |

### F-19 — A deleted user's profile is written back into the audit event

| | |
|---|---|
| Table/object | `platform_outbox.payload` on `user.delete` |
| Growth driver | every account or admin user deletion |
| Current cleanup | the row is deleted after 7 days |
| Impact | The erasure path creates a new copy of the exact data being erased (name, e-mail, phone, targets) and fans it to webhooks and functions. This contradicts a "right to erasure" promise and is easy to miss because the primary row is gone. |
| Fix | For `*.delete`, publish only `{ "$id": id }` (the project-delete trigger already does this); keep actor and timestamp for audit. |

### F-20 — 31 of 44 Cron entries are invisible to the task ledger

| | |
|---|---|
| Table/object | `platform_worker_jobs` |
| Growth driver | one row per interval-gated task only |
| Current cleanup | not applicable |
| Impact | Outbox, storage GC, presences, list cache, push ledger, MQTT, site logs and function executions are not recorded. A failing retention sweep only produces a `console_error` line, so the retention contract silently degrades. |
| Fix | Route the every-minute sweeps through the same ledger (or a sampled counter), and alert when a task has `failures > 0` or `observed` at the batch cap for several runs. |

### F-21 — Expired `waiting` deployments are failed, not removed

| | |
|---|---|
| Table/object | `platform_compute_deployments`, `platform_compute_uploads` |
| Growth driver | every deployment, including abandoned CLI uploads |
| Current cleanup | `deletes.deployments` marks them `failed` and releases upload parts; the row stays forever |
| Impact | A CI system that starts uploads it never finishes creates one permanent deployment row per attempt, with build logs in `document`. The API lists them and the usage gauges count them. |
| Fix | Add a retention for terminal `failed`/`canceled` deployments with no `active_deployment_id` (e.g. 30 days), batched like the other sweeps; keep `ready` deployments until the next one is active or the resource is deleted. |

### F-22 — Team invitations keep recipient and invitation link after delivery

| | |
|---|---|
| Table/object | `platform_team_invite_mail` |
| Growth driver | every team invite |
| Current cleanup | membership cascade only |
| Impact | `destination` (e-mail) and `content` (the sealed invitation URL) remain after `state='sent'` until the membership is deleted, which may be never. A delivered or expired invite no longer needs either value. |
| Fix | Clear `destination` and `content` when the state becomes `sent`/`failed`, and delete the row after the invite is accepted or expires. |

## 9. Top 15 retention risks

Ranked by expected damage (unbounded growth or irreversible privacy exposure first), then by
effort to fix.

1. **Outbox retention is nominal, not real.** `maintenance.outbox` deletes at most 500 rows
   every 10 minutes (72 k/day). Above that churn the 7-day journal grows forever, taking
   `platform_event_log`, `platform_realtime_acl` and webhook deliveries with it. Add an adaptive
   batch and alarm at the cap. (Id reuse on an emptied table is fixed by `0130`.)
2. **`platform_vcs_jobs` is write-only.** Every VCS webhook stores the full provider payload
   with no reader and no delete path: permanent code/metadata retention and an eventual D1 size
   failure.
3. **Message bodies are kept forever.** `platform_messaging_messages` (plus its FTS index)
   retains subject/body/HTML/SMS content and the recipient list indefinitely; only the
   per-recipient delivery journal expires.
4. **Video R2 artifacts have no GC.** Deleting a video or a project removes rows but leaves
   every rendition, segment, caption, thumbnail and sprite in `FILES` forever, with no listing
   sweep to find them.
5. **Personal data is copied into the event journal.** `platform_outbox.payload` carries the
   full user profile (e-mail, phone, push targets) and session client IP, is fanned out to
   webhooks and functions, and even receives decrypted encrypted attributes after commit.
6. **No audit retention and no audit trail after project delete.** The Worker ignores the
   configured 14-day/6-month audit windows, has no audit read path, and blanks all audit rows on
   project deletion — a security and compliance gap in both directions.
7. **User erasure writes the profile back.** `user.delete` publishes `account_profile` into the
   outbox for 7 days, so the deletion path recreates the data it is meant to erase.
8. **`platform_schedules.data` survives the resource.** Message/function payloads remain in
   schedule rows after the message or function is deleted, with no FK and no TTL.
9. **Notifications are unprunable and outlive their project.** No insert, no delete, no sweep,
   and `target_project_id` dangles after project deletion.
10. **Review/report data has no window.** Source excerpts, PR authors, findings, review events
    and token-usage counters accumulate forever; `platform_review_usage` is an unbounded
    token-usage series.
11. **`platform_jwt_session_owners` grows one row per login.** The security rationale is sound,
    but the row is kept forever instead of for the maximum JWT lifetime.
12. **Abandoned VCS OAuth state is never collected.** `platform_vcs_pkce` and
    `platform_vcs_state_locks` grow with every connect attempt and keep verifier material.
13. **R2 has no orphan discovery.** Ledger-only deletion plus best-effort cleanup means function
    inputs, avatar photos and any crashed write leak bytes invisibly; the GC also has a low
    daily ceiling (144 k storage / 288 k build objects).
14. **Usage gauges and monitor series never expire.** Gauges grow with change frequency; monitor
    metrics/signals have no prune at all, so `/v1/usage` and monitor queries degrade over time.
15. **Project delete leaves scratch rows and function input staging.**
    `platform_record_batch` and `platform_record_delete_plan` keep record JSON after a crash;
    `platform_function_input_gc` survives project deletion and leaves its R2 input behind.
    Relation edges are no longer part of this risk (`0131`).

Also material but below the cut: `platform_migrations` (no job retention),
`platform_monitor_alerts` (90-day reference window unused), `platform_proxy_hostnames`
(requires an edge), `platform_webhook_deliveries` (unbatched delete),
`platform_team_invite_mail` (recipient and body kept after send), the 31 every-minute sweeps
that never reach `platform_worker_jobs`, and abandoned `failed` deployments that are marked but
never removed.

## 10. Unbounded tables

Tables with **no age-based deletion**. Cleanup is limited to an API delete, a project/user
cascade, an explicit statement in a request path, or nothing at all. "Driver" is what makes the
table grow.

| Domain | Table(s) | Driver | Why unbounded | Priority |
|---|---|---|---|---|
| VCS | `platform_vcs_jobs` | every VCS webhook | insert-only, no consumer | Critical |
| VCS | `platform_vcs_state_locks` | every OAuth callback | no delete | High |
| VCS | `platform_vcs_pkce` | every authorize start | deleted only when redeemed | High |
| Messaging | `platform_messaging_messages`, `platform_messaging_message_search`, `platform_messaging_message_sequences` | every message | API delete only | Critical |
| Messaging | `platform_messaging_topics`, `platform_messaging_subscribers`, `platform_messaging_provider_catalog`, `platform_messaging_sequences`, `platform_messaging_provider_sequences` | topic/subscriber/provider create | API delete / cascade | Medium |
| Messaging | `platform_messaging_target_sequences`, `platform_messaging_target_sessions` | target registry | user/session cascade, no age | Low |
| Videos | `platform_videos`, `platform_video_sequences`, `platform_video_profiles`, `platform_video_renditions`, `platform_video_rendition_segments`, `platform_video_captions`, `platform_video_caption_segments`, `platform_video_timelines` | every video and rendition | API delete / cascade; R2 not tracked | Critical |
| Reviews | `platform_review_installations`, `platform_review_sequences`, `platform_review_repositories`, `platform_review_reviews`, `platform_review_findings`, `platform_review_learnings`, `platform_review_events`, `platform_review_usage` | every review run | API delete / cascade | High |
| Reviews | `platform_reports`, `platform_insights` | every report/insight | API delete / cascade | High |
| Notifications | `platform_notifications` | every imported notification | no delete path at all | Critical |
| Alerts | `platform_monitor_alerts` | every monitor firing | kept after monitor delete | High |
| Alerts | `platform_monitor_probe_signals`, `platform_monitor_usage_metrics` | probe/sample | no prune, no writer today | Medium |
| Usage | `platform_usage_gauges` | every changed resource count | kept by design | Medium |
| Console | `platform_schedules` | every schedule | no delete on resource delete | High |
| Console | `platform_project_transfers` | every transfer | API delete; `expires_at` unswept | Medium |
| Migrations | `platform_migrations` | every migration job | API delete only | Medium |
| Auth | `platform_jwt_session_owners` | every session ever | never deleted by design | High |
| Auth | `platform_oidc_jwks` | one per IdP URL | global cache, no prune | Low |
| Teams | `platform_team_invite_mail` | every invite | membership cascade only | Medium |
| Storage | `platform_storage_buckets`, `platform_storage_files` (ready), `platform_storage_parts` | every uploaded file | API delete / cascade | High (bytes) |
| Compute | `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_sequences`, `platform_compute_deployment_sequences`, `platform_compute_variables`, `platform_compute_worker_bundles`, `platform_compute_archives`, `platform_function_schedules`, `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications` | every deployment/build/variable | API delete / cascade | High |
| Compute | `platform_function_input_gc` | every execution | cleanup is best-effort, no FK | Medium |
| Records | `platform_database_catalog`, `platform_collection_catalog`, `platform_collection_schema`, `platform_data_records`, `platform_record_sequences`, `platform_catalog_sequences` | tenant writes | cascade only | Expected |
| Records | `platform_record_import_parts` | migration import | collection cascade only, no age | Medium |
| Records | `platform_record_relations` | every relation edge | cascade only (project/collection/record), no age | Expected |
| Records | `platform_record_batch`, `platform_record_delete_plan` | per request | scratch, no age | Medium |
| Proxy | `platform_proxy_hostnames` | every hostname | edge-dependent delete | High |
| Proxy | `platform_proxy_rules` | every custom domain | API delete / cascade | Low |
| Platform | `platform_projects`, `platform_users`, `platform_teams`, `platform_memberships`, `platform_identities`, `platform_legacy_identity_emails`, `platform_user_photos`, `platform_team_photos`, `platform_mfa`, `platform_passkeys`, `platform_passkey_handles`, `platform_client_registrations`, `platform_project_keys`, `platform_project_oauth2`, `platform_project_sequence`, `platform_team_sequences`, `platform_user_sequences` | tenant entities | root data, cascade only | Expected |
| Webhooks | `platform_webhooks` | every webhook | API delete / cascade | Low |
| Ledger | `platform_worker_jobs` | one row per task | never pruned, bounded | None |
| Ledger | all `*_sequences` high-water tables | monotonic counters | intentionally permanent | None |
| Derived | 13 FTS5 tables (`platform_projects_search`, `platform_users_search`, `platform_teams_search`, `platform_memberships_search`, `platform_compute_search`, `platform_messaging_topic_search`, `platform_messaging_subscriber_search`, `platform_messaging_provider_search`, `platform_messaging_message_search`, `platform_record_search`, `platform_monitor_search`, `platform_monitor_alert_search`, `platform_proxy_rules_search`) and 21 views | parent rows | follow parent delete triggers | None |