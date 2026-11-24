# Data-import coverage of `fullboard-migration`

**Status: read-only audit, 2026-11-24.** This report inventories what the Rust SQL
importers under `crates/fullboard/migration/src` can load into D1, what the 113
worker migrations under `crates/fullboard/worker/migrations` created since, and
which of those tables have no importer. It proposes command names and an import
order; it does not implement them and does not touch
`crates/fullboard/migration/src/main.rs`. No Rust file, migration, fixture or RFC
was modified to produce this report.

Reference pinned by the migration tool itself:
`f5ceb0b92ad128b13f81110b85f63d044d426654` (`REFERENCE` in
`crates/fullboard/migration/src/main.rs`).

## Headline counts

| Metric | Value |
|---|---:|
| `*-sql` importers registered in `main.rs` | **15** |
| Non-SQL data modes (3 prepare/local pairs + 1 R2 manifest) | **7** |
| D1 migration files | **113** |
| Tables at rest | **146** |
| FTS5 virtual tables | 13 |
| Views | 25 |
| Triggers | 178 |
| Tables written by a data mode | **46** (31.5 %) |
| …of which by a `*-sql` mode | 40 |
| …of which by an artifact mode | 6 |
| Tables with **no** importer | **100** |
| …needing one | **29** |
| …derived by trigger/view | **15** |
| …runtime-only | **56** |

The 46 imported tables are concentrated in the Phase-1 domains (projects,
identity, access control, databases, storage, compute, messaging). Every service
table added in migrations `0106`–`0119` — webhooks, videos, migration jobs,
reviews, notifications, alerts, VCS, console schedules — has **no importer**; the
fixtures seed D1 with hand-written `INSERT` statements instead
(`crates/fullboard/migration/fixtures/{alerts,vcs,videos-api,webhooks,notifications-usage,migrations-api}-proof.mjs`).

## 1. What the importer set actually is

`main.rs` dispatches on a single positional argument and reads JSONL on stdin:

```text
crates/fullboard/migration/src/main.rs:1352   USAGE
crates/fullboard/migration/src/main.rs:1360   importer table (15 entries)
```

Two families, and they are not the same contract:

1. **`*-sql`** — read JSONL, emit a plain SQL script on stdout. No `BEGIN`,
   no transaction wrapper, no DDL. The operator/applier executes the whole file
   (the proof scripts do `db.exec(importer_output)`, e.g.
   `fixtures/messaging-target-sequence-proof.mjs:41`).
2. **Artifact modes** — `storage-objects` emits a JSON manifest of local blobs for
   R2 upload. `site-assets`, `worker-bundle` and `compute-archive` each *prepare*
   a manifest plus SQL (`objects.jsonl`, `stage.sql`, `publish.sql`), and their
   `-local` twin verifies digests, writes the R2 objects and attaches the row:
   - `crates/fullboard/migration/src/storage.rs:100` (`write_objects`)
   - `crates/fullboard/migration/src/site_assets.rs:46` / `:264`
   - `crates/fullboard/migration/src/compute_archives.rs:135` / `:192`
   - `crates/fullboard/migration/src/compute_bundles.rs:73` / `:105`

**The input is not the public migration API payload.** The JSONL is a dump of the
reference *collections*, not the resource JSON produced by
`POST /v1/migrations/appwrite`. Evidence: `projects-sql` reads a bare project
document with `$sequence`, `keys[].secret`, `auths`, `oAuthProviders`
(`src/projects.rs:1-30`); `users-sql` reads `user.memberships`, `authenticators`,
`challenges`, `tokens`, `targets`, `password`/`hash`/`hashOptions` and session
`secret` digests (`src/users.rs:22-48`; sample:
`fixtures/account-mfa-users.jsonl`). The public JSON export destination only
supports rows (`packages/migration/src/Destinations/JSON.php` →
`getSupportedResources(): [TYPE_ROW]`), so it cannot be the source either.

## 2. Importer inventory

Line shape is the JSON object per line the importer deserialises; `→` lists the
tables it writes.

| Command | Source file | Input line | Writes | Replay behaviour |
|---|---|---|---|---|
| `projects-sql` | `src/projects.rs:91` | project document (no wrapper) | `platform_projects`, `platform_project_keys`, `platform_client_registrations`, `platform_project_oauth2`, `platform_compute_variables` (project vars) | upsert project; delete stale non-ephemeral keys; **delete+insert** client registrations; delete oauth2 when absent |
| `teams-sql` | `src/teams.rs:39` | `{projectId, team}` | `platform_teams` | `ON CONFLICT(project_id,id) DO UPDATE` |
| `users-sql` | `src/users.rs:170` (+ `identities.rs`, `mfa.rs`, `passkeys.rs`) | `{projectId, user}` | `platform_users`, `platform_memberships`, `platform_sessions`, `platform_account_tokens`, `platform_identities`, `platform_legacy_identity_emails`, `platform_mfa` (UPDATE), `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_handles`, `platform_passkey_tokens`, `platform_oauth2_login_proofs`, `platform_messaging_target_sessions` | user upsert; **delete+insert** children per user; targets table rewritten only when the export carries targets |
| `devices-sql` | `src/devices.rs:36` | `{projectId, device}` | `platform_auth_devices` | upsert by `(project_id,id)` |
| `passkey-challenges-sql` | `src/passkey_challenges.rs:41` | `{projectId, challenge}` | `platform_passkey_challenges` | `ON CONFLICT DO NOTHING` |
| `presences-sql` | `src/presences.rs:42` | `{projectId, presence}` | `platform_presences` | upsert by `(project_id,id)` |
| `messaging-sql` | `src/messaging.rs:100` (`message.rs`, `push_ledger.rs`) | `{projectId, topic\|subscriber\|provider\|message\|pushLedger}` | `platform_messaging_topics`, `platform_messaging_subscribers`, `platform_messaging_provider_catalog`, `platform_messaging_messages`, `platform_messaging_push_ledger` | upsert by `(project_id,id)`; sequences preserved |
| `databases-sql` | `src/databases.rs:71` | `{projectId, database}` | `platform_database_catalog` | upsert by `(project_id,id)` |
| `collections-sql` | `src/collections.rs:103` | `{projectId, collection, attributeDetails?}` | `platform_collection_catalog`, `platform_collection_schema` | upsert catalog+schema; delete schema keys absent from the export |
| `records-sql` | `src/records.rs:20` | `{projectId, document\|row}` | `platform_data_records`, `platform_record_import_parts` (staging) | upsert by `(project,database,collection,id)` |
| `storage-sql` | `src/storage.rs:96` | `{kind: bucket\|file\|file_token, projectId, …}` | `platform_storage_buckets`, `platform_storage_files`, `platform_file_tokens` | upsert; bucket generation and object key preserved |
| `storage-objects` | `src/storage.rs:100` | same file stream | R2 manifest (no table) | manifest of SHA-256, size, key |
| `compute-sql` | `src/compute.rs:63` | `{projectId, resourceType, resource, deployments[]}` | `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_variables` (resource vars) | upsert; variables keyed by `(project_id,id)` |
| `site-logs-sql` | `src/site_logs.rs:82` | `{projectId, log}` (`resourceType: sites`) | `platform_site_logs` | upsert by `(project_id,id)` |
| `function-executions-sql` | `src/site_logs.rs:86` | `{projectId, log}` (`resourceType: functions`) | `platform_function_executions` | upsert by `(project_id,id)` |
| `rules-sql` | `src/rules.rs:66` | `{projectId, rule, certificate?, cloudflareHostnameId?, edgeRoutingEnabled?}` | `platform_proxy_rules` | upsert by `id` (domain unique); reads `platform_proxy_hostnames` to avoid re-enabling a reserved host |
| `site-assets` → `site-assets-local` | `src/site_assets.rs:46` / `:264` | deployment bundle + local state | `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications` | content-addressed upsert |
| `worker-bundle` → `-local` | `src/compute_bundles.rs:73` / `:105` | bundle + local state | `platform_compute_worker_bundles` | upsert by `(project,deployment)` |
| `compute-archive` → `-local` | `src/compute_archives.rs:135` / `:192` | archive chunks + local state | `platform_compute_archives`, `platform_compute_archive_parts` | upsert by `(project,deployment,kind[,number])` |

What every `*-sql` importer validates today (the bar a new importer is expected to
meet): JSON per line with a 1-based record number in the error, identifier
sanity (`!id.is_empty() && !id.contains('\0')`), duplicate-identity rejection via
`BTreeSet`, RFC-3339 timestamps, closed enums for status/provider/role, SHA-256
or MD5 digest shape for historical secrets, `$sequence > 0`, a **100 000-byte**
cap per SQL statement (`records.rs:9`, `rules.rs:187`) and a **2 000 000-byte**
cap per D1 value (`records.rs:10`). Secrets are re-sealed with the active
`_APP_OPENSSL_KEY_V{n}` envelope (`src/users/secrets.rs`); plaintext never leaves
the generator.

## 3. D1 schema inventory

`crates/fullboard/worker/migrations` holds 113 files. They declare 146
`CREATE TABLE` names plus one table created by `ALTER TABLE … RENAME TO`
(`platform_identity_emails` → `platform_legacy_identity_emails`,
`0029_external_identities.sql:1`), and one transient name that only exists inside
migration `0049` (`platform_compute_variables_next`, created, copied, renamed,
`0049_project_variables.sql:1-39`). Net: **146 tables at rest**.

Also declared: 13 FTS5 virtual tables (`platform_*_search`), 25 views
(`platform_*_catalog`, `platform_proxy_rule_views`, `platform_identity_emails`, …)
and 178 triggers. Most triggers are what makes an import *work* without an
importer: sequence high-water rows, FTS term rows, search terms and the outbox.

`platform_outbox` (`0004_account_preferences.sql`) is the pivot for the risk
discussion: an import that fires an outbox trigger emits project events, which in
turn fan out to **webhooks** (`0106_webhooks.sql:65-79`) and function dispatch
(`0051_function_event_dispatch.sql`).

## 4. Reference source formats

`app/config/migrations.php` **does not exist in this reference.** The migration
surface is defined by:

| Concern | Path |
|---|---|
| Collection catalogue (attributes, indexes, per-project vs platform) | `app/config/collections.php` merging `app/config/collections/{common,projects,platform,databases,vectorsdb}.php` |
| Service/scope registration of the Migrations API | `app/config/services.php:382`, `app/config/roles.php:125` |
| Exportable resource types (41) | `packages/migration/src/Sources/Appwrite.php:287-356` |
| Resource groups and their composition order | `packages/migration/src/Transfer.php:7-124` |
| Per-resource document shape | `packages/migration/src/Resources/**` |
| JSON/CSV export destinations (rows only) | `packages/migration/src/Destinations/{JSON,CSV}.php`, `src/Appwrite/Platform/Modules/Migrations/Http/Migrations/{JSON,CSV}/**` |
| Internal schema/data migrations (collection list authority) | `src/Appwrite/Migration/Migration.php:180-234`, `src/Appwrite/Migration/Version/V25.php` |
| API docs | `docs/references/migrations/*.md` |

The 41 exportable resource types are `user, team, membership, auth-methods,
policies, oauth2-provider, database, table, column, index, row, document,
attribute, collection, database(documentsdb), database(vectorsdb), bucket, file,
function, deployment, environment-variable, provider, topic, subscriber, message,
site, site-deployment, site-variable, platform, api-key, webhook, smtp,
backup-policy, project-variable, project-protocols, project-labels,
project-preferences, project-services, project-email-template,
project-environment, rule`.

Mapping to the Rust commands:

| Reference resource | Rust command | Notes |
|---|---|---|
| user, team, membership | `users-sql`, `teams-sql` | memberships arrive inside the user document |
| auth-methods, policies, oauth2-provider, platform, api-key, smtp, project-variable, project-protocols, project-labels, project-preferences, project-services, project-environment | `projects-sql` | SMTP/LDAP folded into `project_metadata` (`src/projects.rs:356-443`), OAuth2 into `platform_project_oauth2` |
| database/table/column/index/row/document/attribute/collection (+ documentsdb, vectorsdb) | `databases-sql`, `collections-sql`, `records-sql` | |
| bucket, file | `storage-objects` + `storage-sql` | `file_token` lines are an internal extra, not a public resource |
| function, deployment, environment-variable, site, site-deployment, site-variable | `compute-sql` (+ `site-assets`, `worker-bundle-local`, `compute-archive-local`) | |
| provider, topic, subscriber, message | `messaging-sql` | |
| rule | `rules-sql` | |
| **webhook** | **none** | migrated only as inert `project_metadata.webhooks` (see §6.1) |
| **backup-policy** | **none, no target table** | not modelled in D1 |
| **project-email-template** | **none, no target table** | reference stores them as files, not a collection; the worker has no custom-email-template surface |

Also importable from an internal dump but absent from the public export list, and
already covered: `sessions`, `devices`, `challenges`, `presenceLogs`,
`resourceTokens` (storage file tokens), `executions` (synthesised log lines), and
everything the worker added for sites/functions logs.

## 5. Coverage matrix

Status legend: **D** derived (trigger/view fills it), **R** runtime-only,
**M** missing importer. "Covered" tables are listed by command in §5.1.

### 5.1 Phase-1 domains (covered)

| Domain | Tables | Command |
|---|---|---|
| Projects & console project | `platform_projects`, `platform_project_keys`, `platform_client_registrations`, `platform_project_oauth2` | `projects-sql` |
| Teams & memberships | `platform_teams` | `teams-sql` |
| | `platform_memberships` | `users-sql` |
| Users & security | `platform_users`, `platform_mfa` (UPDATE), `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_handles`, `platform_passkey_tokens`, `platform_oauth2_login_proofs` | `users-sql` |
| Sessions & tokens | `platform_sessions`, `platform_account_tokens`, `platform_messaging_target_sessions` | `users-sql` |
| Identities | `platform_identities`, `platform_legacy_identity_emails` | `users-sql` |
| Devices, challenges, presence | `platform_auth_devices`, `platform_passkey_challenges`, `platform_presences` | `devices-sql`, `passkey-challenges-sql`, `presences-sql` |
| Messaging | `platform_messaging_topics`, `_subscribers`, `_provider_catalog`, `_messages`, `_push_ledger` | `messaging-sql` |
| Databases | `platform_database_catalog`, `platform_collection_catalog`, `platform_collection_schema`, `platform_data_records`, `platform_record_import_parts` | `databases-sql` → `collections-sql` → `records-sql` |
| Storage | `platform_storage_buckets`, `platform_storage_files`, `platform_file_tokens` | `storage-objects` → `storage-sql` |
| Compute | `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_variables` (resource vars; project vars come from `projects-sql`) | `compute-sql` |
| Compute artifacts | `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications`, `platform_compute_worker_bundles`, `platform_compute_archives`, `platform_compute_archive_parts` | `site-assets`, `worker-bundle-local`, `compute-archive-local` |
| Logs | `platform_site_logs`, `platform_function_executions` | `site-logs-sql`, `function-executions-sql` |
| Domains | `platform_proxy_rules` | `rules-sql` |

### 5.2 Service wave (`0101`–`0119`) — per table

| Table | Migration | Status | Command today |
|---|---|---|---|
| `platform_webhooks` | `0106` | **M** | — (only `project_metadata.webhooks`, inert) |
| `platform_webhook_deliveries` | `0106` | R | produced by outbox trigger at runtime |
| `platform_videos` | `0107` | **M** | — |
| `platform_video_profiles` | `0107` | **M** | — |
| `platform_video_renditions` | `0107` | **M** | — |
| `platform_video_rendition_segments` | `0107` | **M** | — |
| `platform_video_captions` | `0107` | **M** | — |
| `platform_video_caption_segments` | `0107` | **M** | — |
| `platform_video_timelines` | `0107` | **M** | — |
| `platform_video_sequences` | `0107` | D | allocator written by `videos/api.rs:143` |
| `platform_migrations` | `0108` | **M** | — (jobs created by `/v1/migrations` only) |
| `platform_review_installations` | `0109` | **M** | only the dev-only `mock.rs:317` callback writes it |
| `platform_review_repositories` | `0109` | **M** | `reviews/repository.rs:167` creates rows from the API |
| `platform_review_reviews` | `0109` | **M** | no `INSERT` in the worker — read/UPDATE only |
| `platform_review_findings` | `0109` | **M** | `reviews/review.rs:409` (service callback) |
| `platform_review_learnings` | `0109` | **M** | `reviews/learning.rs:124` |
| `platform_review_events` | `0109` | **M** | `reviews/review.rs:232` |
| `platform_review_usage` | `0109` | **M** | `reviews/repository.rs:496` |
| `platform_review_sequences` | `0109` | D | per-kind high-water triggers |
| `platform_reports` | `0109` | **M** | read/delete only; "only what an import wrote" (`reviews.rs:7`) |
| `platform_insights` | `0109` | **M** | idem |
| `platform_notifications` | `0110` | **M** | read/UPDATE only, **no writer at all** |
| `platform_usage_events` | `0110` | R | usage pipeline; no writer in this snapshot, and the reference series lives in ClickHouse (not exportable) |
| `platform_usage_gauges` | `0110` | R | `workers/stats.rs:98` |
| `platform_monitors` | `0118` | **M** | API writes them (`alerts.rs:1285`) |
| `platform_monitor_alerts` | `0118` | **M** | no `INSERT`; produced by the evaluator |
| `platform_monitor_sequences` | `0118` | D | allocator trigger |
| `platform_monitor_usage_metrics` | `0118` | R | read-only here; no writer exists yet |
| `platform_schedules` | `0111` | **M** | console CRUD only (`project/directory/schedules.rs:188`) |
| `platform_project_transfers` | `0111` | **M** | console CRUD; rows expire |
| `platform_vcs_installations` | `0112` | **M** | `vcs.rs:1935` (install callback) |
| `platform_vcs_repositories` | `0112` | **M** | `vcs.rs` (repository linking) |
| `platform_vcs_detections` | `0112` | **M** | `vcs.rs` (runtime/framework detection) |
| `platform_vcs_state_locks` | `0112` | R | one-time OAuth/receipt claims |
| `platform_vcs_jobs` | `0112` | R | durable webhook/build fan-out |
| `platform_worker_jobs` | `0119` | R | scheduler bookkeeping |
| `platform_messaging_target_sequences` | `0101` | D | trigger on `platform_users.account_profile.targets` |
| `platform_user_photos` | `0105` | **M** | bytes in R2, metadata written by `avatars/photo.rs:297` |
| `platform_team_photos` | `0105` | **M** | `avatars/photo.rs:325` |

**Console.** The console surfaces reuse tables above: the console tenant is a
`platform_projects` row (`projects-sql`, with `project_metadata` carrying SMTP,
LDAP, labels, prefs, protocols and the legacy webhook array), project numbering is
`platform_project_sequence` (D), and the remaining console-only tables are all
missing importers: `platform_project_transfers`, `platform_schedules`,
`platform_notifications`, `platform_reports`/`platform_insights` and the VCS
install/repository rows the console lists.

**S3.** No tables of its own: `crates/fullboard/worker/src/s3.rs` reads and writes
`platform_storage_buckets` / `platform_storage_files` / R2, so
`storage-objects` + `storage-sql` already cover S3 objects. Nothing to import.

### 5.3 Remaining tables — derived (15)

`platform_catalog_sequences` (0011), `platform_compute_deployment_sequences`
(0056), `platform_compute_sequences` (0045), `platform_function_schedules`
(0046, view + triggers over `platform_compute_resources`),
`platform_identity_emails` (0029, view), `platform_messaging_message_sequences`
(0069), `platform_messaging_provider_sequences` (0068),
`platform_messaging_sequences` (0066), `platform_messaging_target_sequences`
(0101), `platform_monitor_sequences` (0118), `platform_project_sequence` (0057),
`platform_record_sequences` (0010), `platform_review_sequences` (0109),
`platform_team_sequences` (0021), `platform_user_sequences` (0020).

All fifteen are backfilled by their own migration and advanced by `AFTER INSERT`
triggers, so an import that preserves `$sequence` needs no extra step. This is
also why several importers can omit `$sequence` (the trigger allocates one).

### 5.4 Remaining tables — runtime-only (56)

Queue/lease/token state: `platform_auth_attempts` (0017), `platform_email_tokens`
(0025/0026), `platform_jwt_session_owners` (0019),
`platform_session_refresh` (0061), `platform_oauth2_flows` (0062),
`platform_oidc_jwks` (0060), `platform_presence_holds` (0023), `platform_outbox`
(0004), `platform_event_log` (0005), `platform_realtime_acl` (0022),
`platform_function_event_origins`/`platform_function_event_payloads` (0051),
`platform_function_jobs`/`platform_function_input_gc` (0043),
`platform_team_invite_mail` (0021), `platform_worker_jobs` (0119).

In-flight uploads/builds: `platform_storage_parts` (0014),
`platform_storage_gc`/`platform_storage_upload_gc` (0013/0014),
`platform_compute_uploads`/`platform_compute_upload_parts`/
`platform_compute_build_intents` (0052), `platform_compute_build_objects` (0054).

Transactions and query staging: `platform_transactions`,
`platform_transaction_operations` (0079), `platform_transaction_baselines` (0081),
`platform_transaction_patches` (0085), `platform_transaction_upsert_inputs` (0086),
`platform_transaction_upsert_specs` (0088), `platform_transaction_numeric_specs`
(0089), `platform_transaction_operator_fences` (0091),
`platform_transaction_upsert_resolved_inputs` (0092),
`platform_transaction_relations` (0094), `platform_transaction_nested_specs`
(0095), `platform_transaction_views` (0083), `platform_record_create_batch` (0075),
`platform_record_delete_plan` (0098), `platform_record_operator_rows`/
`platform_record_operator_runs` (0090).

Caches and expandable state: `platform_list_cache` (0099), `platform_schema_jobs`
(0012), `platform_proxy_hostnames` (0036, Cloudflare claim state; note
`rules-sql` consults it), `platform_mqtt_connections`/`platform_mqtt_cursors`/
`platform_mqtt_rates` (0073), `platform_messaging_delivery_plans`/
`platform_messaging_delivery_recipients`/`platform_messaging_delivery_mqtt_users`
(0071), `platform_messaging_mqtt_publications` (0072),
`platform_webhook_deliveries` (0106), `platform_vcs_jobs`/
`platform_vcs_state_locks` (0112), `platform_video_sequences` (0107),
`platform_monitor_usage_metrics` (0118), `platform_usage_events`/
`platform_usage_gauges` (0110).

## 6. Gaps inside importers that already exist

These are not new tables; they are fields and rows the current code silently
drops. Each one is a cutover data-loss bug independent of the missing importers.

### 6.1 Webhooks live in two places

`projects-sql` keeps the reference project's embedded `webhooks` array in
`platform_projects.project_metadata.webhooks`, with `secret` and `authPassword`
blanked (`src/projects.rs:455-484`), and the project model still serves that array
(`crates/fullboard/worker/src/project/model.rs:278`). The operational endpoints
read `platform_webhooks` (`crates/fullboard/worker/src/webhooks.rs:1-14`).
After a migration, **the project document lists webhooks that do not exist**, and
the real table is empty. Two consumers, one source document.

### 6.2 `platform_record_relations` is never written

`records-sql` writes `platform_data_records` and `platform_record_import_parts`
only. Nothing in `crates/fullboard/migration/src` mentions
`platform_record_relations`, yet the worker uses it for cascade deletes
(`records/writes/cascade.rs:126,157,250`), relation-scoped deletes
(`records/writes/deletes.rs:242`) and schema teardown
(`catalog_writes.rs:531`). Imported relationships therefore exist in the record
JSON but not in the relation index: **cascades and relation lookups silently
do nothing for migrated data**, while newly created records behave correctly.
This is the single highest-risk data integrity gap in the current tool.

### 6.3 Profile photos are dropped

`platform_user_photos` / `platform_team_photos` (`0105_avatar_photos.sql`)
duplicate `photoId`/`photoSize` from the user/team documents because the public
model hides them. `users-sql` builds the account profile from a **whitelist**
(`src/users.rs:639-684`) that has no `photoId`, and `teams-sql` keeps only
`name`/`prefs`/`billingPlan`. The bytes live in R2 under the avatars module
(`crates/fullboard/worker/src/avatars/photo.rs`) and no mode copies them. Every
migrated account loses its avatar with no error.

### 6.4 `alertsUnsubscribed` is dropped

`0114_console_admin.sql` adds `platform_users.alerts_unsubscribed` and states it:
"the users importer does not carry the attribute yet, so an exported user loses
its opt-outs". Confirmed: the whitelist in `src/users.rs:639-674` has no such
field and no statement writes the column. Migrated console users would silently
start receiving alert mail they had opted out of.

### 6.5 Messaging target order depends on the export

`platform_messaging_target_sequences` is seeded by a trigger from
`account_profile.targets[].$sequence` (`0101_target_sequences.sql:19-51`). If the
JSONL omits `$sequence`, the trigger allocates from array position — correct only
if the export preserved array order. The fixture
`fixtures/messaging-target-sequence-users.jsonl` proves the ordered case; there is
no rejection for the unordered case, and D1 cannot tell the two apart.

## 7. Gap matrix

`Today` = what exists. `Missing command` = the proposed name (§8). FK column lists
what must be loaded first. Replay key is the conflict target a safe re-run needs.

| Table | Reference source | Today | Missing command | FK order | Replay key | Notes |
|---|---|---|---|---|---|---|
| `platform_record_relations` | `databases`/`tablesdb` row relationship attributes (schema `kind=relationship`, junction collections) | `records-sql` ignores relations | `record-relations-sql` (or emit from `records-sql`) | `collections-sql` → `records-sql` → relations | `(project,database,parent_collection,parent_key,parent_id,child_collection,child_key,child_id)` | No FK; must be derived from the row JSON + schema, or from a re-read of `platform_data_records` |
| `platform_webhooks` | platform `webhooks` collection (`packages/migration/src/Resources/Settings/Webhook.php`): `name,url,events,security,httpUser,httpPass,enabled,description` + `projectInternalId` | inert `project_metadata.webhooks` | `webhooks-sql` | projects | `(project_id,id)` | The reference destination dedupes by `(projectInternalId,name)` because it reassigns ids (`Destinations/Appwrite.php:3924-3932`); if ids are preserved, `(project_id,id)` is enough. Export carries **no** `signatureKey`; generate a fresh sealed secret. `security`→`tls`; `httpPass` re-sealed |
| `platform_migrations` | project `migrations` collection (`app/config/collections/projects.php:311`) | none | `migration-jobs-sql` | projects | `(project_id,id)`, unique `(project_id,sequence)` | `credentials` is encrypted and must **never** be exported; keep `response` only. Low value |
| `platform_schedules` | platform `schedules` collection (`resourceType,resourceId,resourceInternalId,resourceUpdatedAt,schedule,interval,data,active,region`) | console CRUD only | `schedules-sql` | projects; functions/sites for `resourceId` | `id` (global PK) | Distinct from `platform_function_schedules`, which derives from the function document. Import both or the console list and the cron diverge |
| `platform_project_transfers` | platform `transfers` collection (`senderType/senderId/senderInternalId`, `recipientType/recipientId/…`, `secret` encrypted, `expire`) | console CRUD only | `transfers-sql` (low priority) | projects, teams | `id` | `expire` is caller-supplied and rows are rejected after it (`project/directory/transfers.rs:305`); skipping them costs nothing once past the cutover window. `resourceType` is fixed to `projects` by a CHECK |
| `platform_monitors` | platform `monitors` collection (`name,teamId,projectId,region,type,resourceType,resourceId,rules,metric,comparator,threshold,window,cooldown,notify,severity,enabled,status,value,evaluatedAt,triggeredAt,alertId`) + probe fields `url,httpMethod,headers,body,statusCodes,certificateDays,domain,record,resolver,answer,host,port,tlsMode,result,latency,code,certificateExpiresAt` | API writes them | `monitors-sql` | projects, teams | `(project_id,id)`, unique `(project_id,sequence)` | `window`/`cooldown` are seconds in the reference; D1 adds `interval_seconds`/`timeout_seconds` (no reference source → default 0). Sequence trigger preserves imported order |
| `platform_monitor_alerts` | platform `monitorAlerts` collection | none (evaluator only) | `monitors-sql` (same file) | monitors | `(project_id,id)`, unique `(project_id,sequence)` | `monitorInternalId`→`monitor_id`; keep resolved alerts even when the monitor is gone |
| `platform_notifications` | platform `notifications` collection (`messageId,recipientHash,type,channel,resourceType,resourceId,projectId,projectInternalId,teamId,teamInternalId,title,body,read,firstSeen,lastSeen` + reference `$permissions`) | **no writer at all**; read/UPDATE only | `notifications-sql` | projects, users/teams (soft) | `(project_id,id)`; dedupe index `(message_id,channel,recipient_hash)` where `message_id<>''` | `sequence` is `INTEGER PRIMARY KEY` here, not `(project,id)`-scoped: assign in export order. `recipientHash` is supplied by the export; do not re-derive. `permissions` column holds the reference ACL |
| `platform_vcs_installations` | platform `installations` collection (`providerInstallationId,organization,provider,personal,personalAccessToken,personalAccessTokenExpiry,personalRefreshToken,reviewNewRepositories`) | install callback | `vcs-sql` | projects | `(project_id,id)`, unique `(project_id,provider,provider_installation_id)` | Tokens are sealed per project; export must carry the plaintext or the historical envelope. **Also write `platform_review_installations`** (§7.1) |
| `platform_review_installations` | same `installations` collection | dev-only mock callback | `vcs-sql` (same file) | projects | `(project_id,id)` | Duplicate model of the same fact; must stay row-for-row with `platform_vcs_installations` (`mock.rs:283-289`) |
| `platform_vcs_repositories` | platform `repositories` collection where `resourceType ∈ {function,site}` (`installationId,providerRepositoryId,resourceType,resourceId,providerPullRequestIds,strength`) | VCS API | `vcs-sql` | `platform_vcs_installations` → compute/sites | `(project_id,id)`; no natural unique → guard on `(installation_id,provider_repository_id,resource_type,resource_id)` | `installationInternalId`/`resourceInternalId` collapse into `installation_id`/`resource_id` |
| `platform_review_repositories` | same `repositories` collection where `resourceType = reviews` | reviews API | `reviews-sql` | `platform_review_installations` | `(project_id,id)`, unique `(project_id,provider_repository_id)`, unique `(project_id,sequence)` | `strength` default `normal`; `sequence` nullable in D1 |
| `platform_review_reviews` | project `reviews` collection (`app/config/collections/projects.php:599`) | no INSERT | `reviews-sql` | review repositories | `(project_id,id)`, unique `(project_id,sequence)` | `repositoryInternalId` → `repository_sequence`; a review outlives its repository row, so do not FK |
| `platform_review_findings` | project `reviewFindings` | service callback | `reviews-sql` | reviews | `(project_id,id)`, unique `(project_id,sequence)` | FK to reviews |
| `platform_review_learnings` | project `reviewLearnings` | service callback | `reviews-sql` | review repositories | `(project_id,id)`, unique `(project_id,sequence)` | No FK; keeps `repository_sequence` |
| `platform_review_events` | project `reviewEvents` | service callback | `reviews-sql` | reviews | `(project_id,id)`, unique `(project_id,sequence)` | `data` JSON object/array |
| `platform_review_usage` | project `reviewUsage` + `reviewChats` (`resourceType` selects the parent) | service callback | `reviews-sql` | reviews / review chats | `(project_id,id)`, unique `(project_id,sequence)` | `reviewChats` has no table: keep as `resource_type='reviewChats'` rows or drop with a report |
| `platform_reports` | platform `reports` collection (+ project `reviews` for `insights` back-reference) | read/delete only | `reports-sql` | projects | `(project_id,id)`, unique `(project_id,sequence)` | The reviews module states reports are "only what an import wrote" (`reviews.rs:7`) |
| `platform_insights` | platform `insights` collection | read only | `reports-sql` (same file) | reports | `(project_id,id)`, unique `(project_id,sequence)` | FK to reports; `ctas` JSON |
| `platform_videos` | project `videos` collection | videos API | `videos-sql` | projects, storage buckets/files | `(project_id,id)`, unique `(project_id,sequence)` | **Insert fires 8 outbox triggers** (`0107:172-238`): imported videos emit `videos.<id>.create`. Must be suppressed or run before webhooks/function dispatch is live |
| `platform_video_profiles` | project `videosProfiles` | videos API | `videos-sql` | projects | `(project_id,id)`, unique dimension tuple | Project-scoped profiles; no reference to a video |
| `platform_video_renditions` | project `videosRenditions` | videos API | `videos-sql` | videos, profiles | `(project_id,id)`, unique `(project_id,video_id,output,profile_id)` | Artifact files live in R2 (`videos/{project}/…`) → needs a manifest mode, not only SQL |
| `platform_video_rendition_segments` | project `videosRenditionsSegments` | videos API | `videos-sql` | renditions | `(project_id,id)` | Segment bytes in R2 |
| `platform_video_captions` | project `videosCaptions` | videos API | `videos-sql` | videos | `(project_id,id)` | `file_object_key` must be the R2 key written by the manifest |
| `platform_video_caption_segments` | project `videosCaptionsSegments` | videos API | `videos-sql` | captions | `(project_id,id)` | Segment bytes in R2 |
| `platform_video_timelines` | project `videosTimelines` | videos API | `videos-sql` | videos | `(project_id,id)`, unique `(project_id,video_id,name)` | Timeline JSON in R2 |
| `platform_user_photos` | `users.photoId`/`photoSize` + avatar bytes | dropped by the profile whitelist | `avatars-sql` + `avatars-objects` | users → (R2) → photos | `(project_id,user_id)` | Needs both a manifest (bytes → avatars bucket) and the row |
| `platform_team_photos` | `teams.photoId`/`photoSize` + bytes | dropped | `avatars-sql` + `avatars-objects` | teams → (R2) → photos | `(project_id,team_id)` | idem |

### 7.1 The installation split

The reference has **one** `installations` collection. The port has two tables and
writes both only from the development mock (`crates/fullboard/worker/src/mock.rs:283`).
`0109_reviews.sql:7-9` says so explicitly: "The VCS module that owns installations
is not ported yet; when it lands it should adopt this table (or take it over with
a migration) instead of adding a second one." Any importer must either write both
rows in one statement pair or the split must be collapsed first.

### 7.2 The reference-destination semantics that are *not* the same as a D1 import

`packages/migration/src/Destinations/Appwrite.php` is the reference's *importer*:
it reassigns `$id` (`Id::unique()`), regenerates webhook signing keys, dedupes by
business keys, and returns `skip` for duplicates. Our SQL importers do the
opposite: they **preserve** ids and `$sequence` so HTTP responses match the source.
New importers must follow the Rust convention (preserve id), and only generate
material that cannot be exported (webhook signature key, invitation/transfer
secrets when absent).

## 8. Proposed commands and safe import order

Names follow the existing `{resource}-sql` convention (`main.rs:1360`,
`function-executions-sql` is the precedent for a plural resource). No `main.rs`
edit is proposed here beyond the registration line each command needs.

### 8.1 Proposed commands

| Command | Emits | Input line |
|---|---|---|
| `webhooks-sql` | `platform_webhooks` | `{projectId, webhook:{id,name,description,url,events,security,httpUser,httpPass,enabled,createdAt,updatedAt}}` |
| `notifications-sql` | `platform_notifications` | `{projectId, notification:{…, recipientHash, permissions}}` |
| `monitors-sql` | `platform_monitors`, `platform_monitor_alerts` | `{projectId, monitor\|alert:{…}}` |
| `schedules-sql` | `platform_schedules` | `{projectId, schedule:{…}}` |
| `transfers-sql` | `platform_project_transfers` | `{projectId, transfer:{…}}` |
| `vcs-sql` | `platform_vcs_installations`, `platform_review_installations`, `platform_vcs_repositories`, `platform_vcs_detections` | `{projectId, installation\|repository\|detection:{…}}` |
| `reviews-sql` | `platform_review_repositories`, `_reviews`, `_findings`, `_learnings`, `_events`, `_usage` | `{projectId, repository\|review\|finding\|learning\|event\|usage:{…}}` |
| `reports-sql` | `platform_reports`, `platform_insights` | `{projectId, report\|insight:{…}}` |
| `videos-sql` | the eight `platform_video_*` tables | `{projectId, video\|profile\|rendition\|renditionSegment\|caption\|captionSegment\|timeline:{…}}` |
| `avatars-sql` | `platform_user_photos`, `platform_team_photos` | `{kind: user\|team, projectId, photo:{ownerId,photoId,mimeType,size,path}}` |
| `migration-jobs-sql` | `platform_migrations` | `{projectId, migration:{…}}` — must reject any `credentials` field |
| `record-relations-sql` | `platform_record_relations` | derived from `{projectId, document\|row}` (same input as `records-sql`) |

Two of these need a companion artifact mode (R2 bytes plus row), mirroring the
existing `storage-objects` + `storage-sql` pair:

- `videos-objects` — manifest of rendition/caption/timeline artifacts under
  `videos/{projectId}/{videoId}/…`, SHA-256 verified.
- `avatars-objects` — manifest of profile-photo bytes, MD5 verified (the avatar
  route serves by digest).

### 8.2 Import order

Ordering constraints come from the FKs in `crates/fullboard/worker/migrations`
and from the trigger fan-out. Apply each phase only after the previous one has
been verified; the database must be closed to writes (the reference RFC already
requires "accès publics fermés", `rfc/migration-rust-cloudflare.md:290`).

```
0. wrangler d1 migrations apply            (schema only, no data)
1. projects-sql                             projects, keys, platforms, oauth2, project vars
2. teams-sql      × console, then projects  teams
3. users-sql      × console, then projects  users, memberships, sessions, MFA, passkeys, targets
4. devices-sql, passkey-challenges-sql, presences-sql
5. messaging-sql                            needs users (targets) and providers
6. compute-sql                              functions/sites/deployments/vars
   worker-bundle-local, compute-archive-local
7. rules-sql                                needs deployments for deployment rules
8. databases-sql → collections-sql → records-sql
9. storage-objects → storage-sql            R2 first, then rows
10. site-assets
11. site-logs-sql, function-executions-sql
12. vcs-sql                                 needs projects + compute resource ids
13. reviews-sql                             needs vcs install/repositories (shared rows)
14. reports-sql                             needs reviews for report/insight parents
15. videos-objects → videos-sql             rows last: insertion emits outbox events
16. avatars-objects → avatars-sql
17. monitors-sql                            needs teams for notify roles
18. schedules-sql                           needs functions/sites/messages
19. notifications-sql                       needs users/teams for recipients
20. webhooks-sql                            LAST: the outbox trigger fans out to every
                                            enabled webhook, so backfilled webhooks must
                                            not exist while earlier phases emit events
21. migration-jobs-sql                      history only
22. record-relations-sql                    after all records; safe to re-run
```

Why `webhooks-sql` is last and not first: `platform_webhook_deliveries` is filled
by an `AFTER INSERT ON platform_outbox` trigger (`0106_webhooks.sql:65-79`). A
phase that fires an outbox trigger would queue deliveries for *historical* events
to freshly imported webhooks. Existing importers stay silent on purpose:
`storage-sql` writes tokens with `legacy = 1` (`0015_file_tokens.sql:24`, trigger
guarded on `legacy = 0`) and buckets with `policy_revision = 0`
(`0013_storage.sql:37`), and `users-sql` writes users/sessions without the
`native_registration` / `native_session` flags (`0017_identity.sql:42,50`).
**`platform_videos` has no such guard**: its eight `AFTER INSERT` triggers
(`0107_videos.sql:172-238`) fire for every imported row. Importing webhooks after
the event-producing phases — and not importing videos while webhooks exist —
avoids a delivery storm against customer endpoints. The same reasoning applies to
`platform_function_event_origins` (`0051`): imports should not enqueue function
runs.

### 8.3 Validation expectations for every new importer

Modelled on the existing ones (`src/users.rs`, `src/records.rs`, `src/storage.rs`):

1. **Line discipline** — one JSON object per line, blank lines skipped, every
   error names the 1-based record number and the field.
2. **Identity** — non-empty project and document id, no NUL; duplicate ids inside
   one file are a hard error, not a silent merge.
3. **Time** — RFC-3339 only; `$createdAt` is required where the table has
   `created_at_ms`, `$updatedAt` falls back to `$createdAt`.
4. **Enums** — reject values outside the D1 CHECK list (`status`, `type`,
   `severity`, `provider_type`, `output`, …) before emitting SQL, so a bad export
   fails at generation time with a line number instead of mid-batch in D1.
5. **Ordering** — carry `$sequence` when present; never invent one; let the
   allocator trigger fill it only when the source had none.
6. **Secrets** — re-seal with the active key version; refuse to emit plaintext; a
   masked-only secret (`httpPass`, `personalAccessToken`) must be reported as a
   **warning** (value lost, endpoint still created) rather than silently written
   empty.
7. **Event suppression** — follow the existing guard-column pattern
   (`legacy = 1` for file tokens, `policy_revision = 0` for buckets,
   `native_registration` / `native_session` for users and sessions). The tables
   without a guard (`platform_videos` and its renditions/captions) need one added
   in a migration before an importer can write them without emitting
   `videos.*` events, rather than dropping triggers around the import.
8. **Size** — keep the 100 000-byte statement and 2 000 000-byte value caps;
   reject with the record number.
9. **Determinism** — sort statements by sequence then id so two runs of the same
   file produce byte-identical SQL (the existing projects/users importers already
   sort; `src/users.rs:195-203`).

### 8.4 Rollback expectations

- Importers emit **no transaction wrapper**. A phase applied as one `d1 execute`
  is atomic only if the caller passes it as one batch; a large phase split into
  chunks leaves a partial state.
- Re-running the same file must converge (upsert + delete-stale children). That is
  true for the existing four multi-child importers (`projects`, `users`,
  `collections`, `messaging`) and must be a design rule for every new one.
- Re-running against a **live** database is *not* safe for `users-sql`: it deletes
  and re-inserts memberships/sessions from the export, discarding anything created
  after the dump. State this in each importer's usage text and keep the reference
  rule: import into a closed/prepared D1 only.
- Rollback = restore the pre-import D1 backup (`ops.rs` has no inverse command;
  `maintenance` only prunes expired rows). The practical rollback path is
  `freeze-candidate`/`verify-candidate` on an empty state plus re-import, which is
  what `crates/fullboard/migration/src/candidate.rs` already supports.
- Every new importer needs a D1 proof fixture in the style of
  `fixtures/*-proof.sql` asserting **counts and ordering**, and a candidate-side
  proof `.mjs` that applies the generated SQL to a fresh Miniflare D1 and reads
  the rows back through the HTTP surface.

## 9. Top 10 highest-risk missing importers

Ranked by data loss and by how silently the loss manifests after cutover.

1. **`record-relations-sql`** (`platform_record_relations`). Relationships exist
   in the record JSON but not in the relation index. Cascades, relation-scoped
   deletes and schema teardown silently match nothing on migrated data — the
   failure looks like "delete did not propagate", long after the migration window.
2. **`vcs-sql`** (`platform_vcs_installations`, `platform_vcs_repositories`,
   `platform_vcs_detections`, plus `platform_review_installations`). Provider
   tokens are sealed per project and cannot be recreated from the API; a missing
   import breaks every Git deployment and every code-review repository. The
   one-collection/two-tables split (§7.1) makes a naive importer wrong.
3. **`reviews-sql`**. `platform_review_reviews` has **no INSERT anywhere in the
   worker** — history exists only if it is imported. Findings, learnings and
   usage are billing/audit evidence and cannot be regenerated (the analysis
   service is external, `crates/fullboard/worker/src/reviews.rs:1-11`).
4. **`webhooks-sql`**. Today a migrated project shows webhooks in its document
   while `platform_webhooks` is empty (§6.1): every customer integration stops
   with no error. The signing key cannot be exported and must be regenerated, so
   customers must re-subscribe with the new secret. The import must run after the
   event-producing phases, otherwise later imports would deliver historical
   events to freshly imported endpoints.
5. **`videos-sql`**. Eight tables plus R2 artifacts. Insertion fires 8 outbox
   triggers, so a careless import emits `videos.<id>.create` for the whole
   catalogue, fanning out to webhooks and functions; rendition/caption/timeline
   rows are useless without the matching R2 objects.
6. **`monitors-sql`** (`platform_monitors`, `platform_monitor_alerts`). Losing
   monitors means customers stop being alerted about outages — a silent
   operational failure. Probe fields (`url`, `statusCodes`, `tlsMode`,
   `certificateDays`) have no equivalent anywhere else in D1.
7. **`avatars-sql` + `avatars-objects`**. The profile whitelist already drops
   `photoId`/`photoSize` (§6.3) and no mode copies the bytes: every account and
   team loses its avatar, with no error and no way to reconstruct it.
8. **`notifications-sql`**. `platform_notifications` has **no writer** in the
   worker; the notification centre is permanently empty for migrated console
   users unless imported. The dedupe index (`message_id,channel,recipient_hash`)
   also means a sloppy re-import silently collapses distinct rows.
9. **`schedules-sql`**. The console `schedules` list (`0111`) and the derived
   `platform_function_schedules` (`0046`, view over the function document) are two
   representations of the same intent. Importing one and not the other either hides
   schedules from the Console or double-schedules executions/messages.
10. **`reports-sql`** (`platform_reports`, `platform_insights`). Read-only in the
    worker by design ("only what an import wrote"); skipping it loses every
    Advisor report and insight, and there is no API path to recreate them.
    (`migration-jobs-sql` is deliberately excluded from the top 10: history only,
    and `credentials` must not be exported at all.)

## Appendix A — reconciliation of the 146 tables

| Status | Count | List origin |
|---|---:|---|
| Covered by `*-sql` | 40 | §2 |
| Covered by artifact modes | 6 | §2 |
| Derived (trigger/view) | 15 | §5.3 |
| Runtime-only | 56 | §5.4 |
| Missing importer | 29 | §7 |
| **Total** | **146** | 145 `CREATE TABLE` at rest + `platform_legacy_identity_emails` (renamed in `0029`); `platform_compute_variables_next` (transient in `0049`) excluded |

## Appendix B — commands that were checked and are not import gaps

- `maintenance`, `queue-count-*`, `queue-retry`, `stats-resources`, `usage-setup`,
  `vars`, `doctor` (`crates/fullboard/migration/src/ops.rs:121-134`) are operator
  surfaces, not data importers.
- `parity-http`, `parity-realtime`, `proxy-edge-proof`,
  `oauth2-provider-proof`, `graphql-contracts`, `runtime-contracts`,
  `runtime-catalog`, `files`, `contracts`, `freeze-candidate`,
  `verify-candidate` produce or compare evidence; none writes application data.
- `oidc-mock-jwk` writes a JWKS fixture, not a table.