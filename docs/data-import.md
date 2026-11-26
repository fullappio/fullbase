# Data-import coverage of `fullboard-migration`

**Status: read-only audit, re-derived 2026-11-25T00:24Z (HEAD `2c30e55b20` plus the working tree).**
This report inventories what the Rust SQL importers under
`crates/fullboard/migration/src` can load into D1, what the 131 worker
migrations under `crates/fullboard/worker/migrations` created, and what is still
missing. It cites the CLI usage printed by the migration source (`main.rs`
`USAGE`) and the replayed schema. No Rust file, migration, fixture or RFC was
modified to produce this report.

Reference pinned by the migration tool itself:
`f5ceb0b92ad128b13f81110b85f63d044d426654` (`REFERENCE` in
`crates/fullboard/migration/src/main.rs`).

The earlier 116-file / 15-importer revision of this document is superseded: every
service importer it proposed now exists, `platform_record_relations` and
`alertsUnsubscribed` are imported, and the avatar/video object modes are
implemented as prepare-only emitters. What remains is the R2 applier step for
those manifests and the review-chat model; see §6 and §7.

## Headline counts

| Metric | Value |
|---|---:|
| `*-sql` importer families registered in `main.rs` | **29** |
| …accepted command names (2 aliases: `migrations-sql`/`migration-jobs-sql`, `alerts-sql`/`monitors-sql`) | 31 |
| Artifact-mode families (`storage-objects`, `site-assets`, `worker-bundle`, `compute-archive`, `avatars-objects`, `videos-objects`) | **6** |
| …accepted names (`site-assets`/`worker-bundle`/`compute-archive` each have a `-local` twin) | 9 |
| Manifest modes (`import-manifest`, `verify-import`) | 2 |
| Operator/evidence modes (not data importers, Appendix B) | 22 |
| Total CLI modes in the usage string | 64 |
| D1 migration files | **131** |
| Application tables at rest | **154** (all `STRICT`) |
| FTS5 virtual tables | 13 |
| FTS5 shadow tables | 65 |
| `sqlite_master` tables (154 + 13 + 65 + `sqlite_sequence`) | 233 |
| Views | 22 |
| Explicit indexes | 225 |
| Triggers | 183 |
| Tables written by a data mode | **78** (51.3 %) |
| …of which by a `*-sql` mode | 72 |
| …of which by an artifact mode | 6 |
| Tables derived by trigger/view (no importer needed) | **15** |
| Runtime-only tables | **61** |
| Tables with no importer, derivation or runtime owner | **0** |

The 78 imported tables are no longer concentrated in Phase 1: webhooks, videos,
migration jobs, reviews, reports, notifications, usage, monitors/alerts,
schedules, project transfers, avatars, VCS and record relations all have an
importer now. `project-secrets-sql` seals SMTP/LDAP passwords that predate the
at-rest envelope. The only workspace rows with no data path left are
`reviewChats` (no table) and the R2 upload of the two media manifests.

## 1. What the importer set actually is

`main.rs` dispatches on a single positional argument and reads JSONL on stdin:

```text
crates/fullboard/migration/src/main.rs:1430   USAGE (64 modes)
crates/fullboard/migration/src/main.rs:1437   importer table
```

Three data families, and they are not the same contract:

1. **`*-sql`** — read JSONL, emit a plain SQL script on stdout. No `BEGIN`, no
   transaction wrapper, no DDL. The operator/applier executes the whole file (the
   proof scripts do `db.exec(importer_output)`).
2. **Artifact modes** — `storage-objects` emits a JSON manifest of local blobs for
   R2 upload. `site-assets`, `worker-bundle` and `compute-archive` each *prepare*
   a manifest plus SQL (`objects.jsonl`, `stage.sql`, `publish.sql`), and their
   `-local` twin verifies digests, writes the R2 objects and attaches the row:
   - `crates/fullboard/migration/src/storage.rs` (`write_objects`)
   - `crates/fullboard/migration/src/site_assets.rs`
   - `crates/fullboard/migration/src/compute_archives.rs`
   - `crates/fullboard/migration/src/compute_bundles.rs`
   `avatars-objects` and `videos-objects` are **prepare-only** media emitters:
   they open every blob once and write `objects.jsonl` plus coverage, but they
   have no `-local` twin that uploads to R2. See §6.2/§6.3.
3. **Manifest modes** — `import-manifest` freezes `{table, projectId}` checksums
   from a live D1 and `verify-import` compares a dump against them. They read or
   compare rows; they do not import.

**The input is not the public migration API payload.** The JSONL is a dump of the
reference *collections*, not the resource JSON produced by
`POST /v1/migrations/appwrite`. Evidence: `projects-sql` reads a bare project
document with `$sequence`, `keys[].secret`, `auths`, `oAuthProviders`
(`src/projects.rs`); `users-sql` reads `user.memberships`, `authenticators`,
`challenges`, `tokens`, `targets`, `password`/`hash`/`hashOptions` and session
`secret` digests (`src/users.rs`; sample `fixtures/account-mfa-users.jsonl`). The
public JSON export destination only supports rows
(`packages/migration/src/Destinations/JSON.php` → `getSupportedResources():
[TYPE_ROW]`), so it cannot be the source either.

## 2. Importer inventory

Line shape is the JSON object per line the importer deserialises; `→` lists the
tables it writes. Function names are stable; line numbers drift.

| Command | Source | Input line | Writes | Replay behaviour |
|---|---|---|---|---|
| `projects-sql` | `src/projects.rs` `write_sql` | project document (no wrapper) | `platform_projects`, `platform_project_keys`, `platform_client_registrations`, `platform_project_oauth2`, `platform_compute_variables` (project vars) | upsert project; delete stale non-ephemeral keys; **delete+insert** client registrations; delete oauth2 when absent |
| `project-secrets-sql` | `src/project_secrets.rs` `write_sql` | `{id, project_metadata}` or `{projectId, metadata}` | `platform_projects.project_metadata` (UPDATE only: `smtp.sealedPassword`, `ldap.sealedBindPassword`) | seals a clear SMTP/LDAP password with the current `_APP_OPENSSL_KEY`, reseals an older envelope, preserves `sealed:unavailable`, refuses a malformed envelope or a missing key; guarded by `$updatedAt`, idempotent. The `0144_project_metadata_secrets.sql` work list and triggers keep the inventory current |
| `teams-sql` | `src/teams.rs` `write_sql` | `{projectId, team}` | `platform_teams` | `ON CONFLICT(project_id,id) DO UPDATE` |
| `users-sql` | `src/users.rs` `write_sql` (+ `users/{identities,mfa,passkeys}.rs`) | `{projectId, user}` | `platform_users`, `platform_memberships`, `platform_sessions`, `platform_account_tokens`, `platform_identities`, `platform_legacy_identity_emails`, `platform_mfa` (UPDATE), `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_tokens`, `platform_oauth2_login_proofs`, `platform_messaging_target_sessions`; **clears** `platform_passkey_handles` | user upsert (including `alerts_unsubscribed`); delete+insert children per user; targets rewritten only when the export carries targets. Passkey handles are not exported: a migrated passkey re-registers its handle on first use |
| `devices-sql` | `src/devices.rs` `write_sql` | `{projectId, device}` | `platform_auth_devices` | upsert by `(project_id,id)` |
| `passkey-challenges-sql` | `src/passkey_challenges.rs` `write_sql` | `{projectId, challenge}` | `platform_passkey_challenges` | `ON CONFLICT DO NOTHING` |
| `presences-sql` | `src/presences.rs` `write_sql` | `{projectId, presence}` | `platform_presences` | upsert by `(project_id,id)` |
| `messaging-sql` | `src/messaging.rs` `write_sql` (+ `messaging/{message,push_ledger}.rs`) | `{projectId, topic\|subscriber\|provider\|message\|pushLedger}` | `platform_messaging_topics`, `_subscribers`, `_provider_catalog`, `_messages`, `_push_ledger` | upsert by `(project_id,id)`; sequences preserved |
| `databases-sql` | `src/databases.rs` `write_sql` | `{projectId, database}` | `platform_database_catalog` | upsert by `(project_id,id)` |
| `collections-sql` | `src/collections.rs` `write_sql` | `{projectId, collection, attributeDetails?}` | `platform_collection_catalog`, `platform_collection_schema` | upsert catalog; schema keys merged: a stored key keeps its position and takes the file's definition, a new key is appended, a key absent from the file is kept |
| `records-sql` | `src/records.rs` `write_sql` | `{projectId, document\|row}` | `platform_data_records`, `platform_record_import_parts` (staging), `platform_record_relations` (derived at the end of the file) | upsert by `(project,database,collection,id)`: same sequence merges the supplied members into the stored record, a different sequence replaces it; an available non-relationship schema attribute the record lacks is stored as its default or `null`; relation rows derived from the imported records and the collection schema |
| `record-relations-sql` | `src/records.rs` `write_relations_sql` | same record JSONL as `records-sql` | `platform_record_relations` | re-derives junction rows for the `(project,database)` scopes in the file from **already imported** records and schema; `ON CONFLICT DO NOTHING`, safe to re-run |
| `transactions-sql` | `src/transactions.rs` `write_sql` | `{projectId, transaction, logs[]}` (reference `transactions` document + `transactionLogs`) | `platform_transactions`, `platform_transaction_operations` | upsert by `(project_id,id)`; journal positions upserted and trimmed to the file's logs; only `create` logs; the schema revision is read from the imported collection, so a log for a missing collection fails |
| `storage-sql` | `src/storage.rs` `write_sql` | `{kind: bucket\|file\|file_token, projectId, …}` | `platform_storage_buckets`, `platform_storage_files`, `platform_file_tokens` | upsert; bucket generation and object key preserved |
| `storage-objects` | `src/storage.rs` `write_objects` | same file stream | R2 manifest (no table) | manifest of SHA-256, size, key |
| `avatars-objects` | `src/storage.rs` `avatars_objects` | the `avatars-sql` JSONL + `<blob-root>` + `<output-dir>` | R2 manifest `objects.jsonl` + coverage (no table) | prepare-only: opens each blob once, verifies size/MIME by magic bytes and the namespaced key; writes `{project}/avatars/{users,teams}/{owner}/{photo}`. No upload twin |
| `videos-objects` | `src/storage.rs` `videos_objects` | the `videos-sql` JSONL + an `artifacts.jsonl` + `<blob-root>` + `<output-dir>` | R2 manifest `objects.jsonl` + coverage (no table) | prepare-only: rendition segments, captions, caption segments and timelines under `videos/{project}/…`; SHA-256 per object. No upload twin |
| `compute-sql` | `src/compute.rs` `write_sql` | `{projectId, resourceType, resource, deployments[]}` | `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_variables` (resource vars) | upsert; variables keyed by `(project_id,id)` |
| `site-logs-sql` | `src/site_logs.rs` `write_sql` | `{projectId, log}` (`resourceType: sites`) | `platform_site_logs` | upsert by `(project_id,id)` |
| `function-executions-sql` | `src/site_logs.rs` `write_functions_sql` | `{projectId, log}` (`resourceType: functions`) | `platform_function_executions` | upsert by `(project_id,id)` |
| `rules-sql` | `src/rules.rs` `write_sql` | `{projectId, rule, certificate?, cloudflareHostnameId?, edgeRoutingEnabled?}` | `platform_proxy_rules` | upsert by `id` (domain unique); reads `platform_proxy_hostnames` to avoid re-enabling a reserved host |
| `webhooks-sql` | `src/services.rs` `write_webhooks_sql` | `{projectId, webhook}` | `platform_webhooks` | upsert `(project_id,id)`; `security`→`tls`; `httpPass` re-sealed; a webhook without a signature secret gets a fresh sealed 64-byte key (the same behaviour as the reference destination) |
| `videos-sql` | `src/services.rs` `write_videos_sql` | `{projectId, profile\|video\|…}` with nested `renditions`, `renditionSegments`, `captions`, `captionSegments`, `timelines` | `platform_video_profiles`, `platform_videos`, `platform_video_renditions`, `platform_video_rendition_segments`, `platform_video_captions`, `platform_video_caption_segments`, `platform_video_timelines`, `platform_video_sequences`; **deletes** the `platform_outbox` rows and `platform_webhook_deliveries` candidates those inserts generate | upsert by `(project_id,id)`; explicit high-water write for `video_sequences`; events suppressed by deleting the exact outbox rows (apply with the instance closed to writes) |
| `migrations-sql`, `migration-jobs-sql` | `src/services.rs` `write_migrations_sql` | `{projectId, migration}` | `platform_migrations` | upsert `(project_id,id)`, unique `(project_id,sequence)` and `(project_id,idempotencyKey)`; **rejects any `credentials` field** |
| `reviews-sql` | `src/services.rs` `write_reviews_sql` | `{projectId, installation\|repository\|review\|learning\|report\|…}` with nested `findings`, `events`, `usage`, `insights` | `platform_review_installations`, `_repositories`, `_reviews`, `_findings`, `_learnings`, `_events`, `_usage`, `platform_reports`, `platform_insights` | upsert by `(project_id,id)`; sequences preserved |
| `reports-sql` | `src/services.rs` `write_reports_sql` | same `report`/`insights` shape as `reviews-sql` | `platform_reports`, `platform_insights` | alias of `write_reviews_sql` |
| `notifications-sql` | `src/services.rs` `write_notifications_sql` | `{projectId, notification}` | `platform_notifications` | upsert `(project_id,id)`; unique `(project_id,message_id,channel,recipient_hash)` dedupes a message per recipient; `permissions` kept as the reference ACL |
| `usage-sql` | `src/services.rs` `write_usage_sql` | `{projectId, event\|gauge}` | `platform_usage_events`, `platform_usage_gauges` | `ON CONFLICT(sequence) DO UPDATE` guarded by `project_id`; the table is chosen by `kind`/`type` |
| `alerts-sql`, `monitors-sql` | `src/services.rs` `write_alerts_sql` | `{projectId, monitor\|alert}` | `platform_monitors`, `platform_monitor_alerts`, `platform_monitor_sequences` | upsert `(project_id,id)`; sequence high-water preserved |
| `schedules-sql` | `src/services.rs` `write_schedules_sql` | `{projectId, schedule}` | `platform_schedules` | upsert by `id`; distinct from `platform_function_schedules` (derived from the function document) |
| `project-transfers-sql` | `src/services.rs` `write_transfers_sql` | `{projectId, transfer}` | `platform_project_transfers` | upsert `ON CONFLICT(id)`; `resourceType` must be `projects`, sender must be a team, recipient fields must agree with `status`. Secrets: sealed envelope accepted verbatim, reference `aes-128-gcm` envelope resealed, `sealed:unavailable` stored as the documented placeholder; **plaintext is refused**. See §6.5 for claimability |
| `avatars-sql` | `src/services.rs` `write_avatars_sql` | `{kind: user\|team, projectId, photo:{ownerId,photoId,mimeType,size,updatedAt}}` (or `user`/`team` instead of `photo`) | `platform_user_photos`, `platform_team_photos` | upsert `(project_id,user_id)` / `(project_id,team_id)`; metadata only — the bytes need §6.2 |
| `vcs-sql` | `src/services.rs` `write_vcs_sql` | `{projectId, installation\|repository\|detection}` | `platform_vcs_installations`, `platform_review_installations`, `platform_vcs_repositories`, `platform_vcs_detections` | upsert `(project_id,id)`; writes the matching review-installation row for every VCS installation (one reference collection, two port tables) |
| `site-assets` → `site-assets-local` | `src/site_assets.rs` | deployment bundle + local state | `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications` | content-addressed upsert |
| `worker-bundle` → `worker-bundle-local` | `src/compute_bundles.rs` | bundle + local state | `platform_compute_worker_bundles` | upsert by `(project,deployment)` |
| `compute-archive` → `compute-archive-local` | `src/compute_archives.rs` | archive chunks + local state | `platform_compute_archives`, `platform_compute_archive_parts` | upsert by `(project,deployment,kind[,number])` |

What every `*-sql` importer validates (the bar a new importer is expected to
meet): JSON per line with a 1-based record number in the error, identifier
sanity (`!id.is_empty() && !id.contains('\0')`), duplicate-identity rejection via
`BTreeSet`, RFC-3339 timestamps, closed enums for status/provider/role, SHA-256 or
MD5 digest shape for historical secrets, `$sequence > 0`, a **100 000-byte** cap
per SQL statement (`records.rs`, `rules.rs`) and a **2 000 000-byte** cap per D1
value (`records.rs`). Secrets are re-sealed with the active
`_APP_OPENSSL_KEY_V{n}` envelope (`src/users/secrets.rs`); plaintext never leaves
the generator.

## 3. D1 schema inventory

`crates/fullboard/worker/migrations` holds **131** files (`0001`–`0145`; one file per number), and the gaps are listed in
[`migration-lint.md`](migration-lint.md) §2). Replaying every file in order with
`node:sqlite` and `PRAGMA foreign_keys=ON` applies **131/131** without an error
and yields:

| Object | Count |
|---|---:|
| Application tables (all `STRICT`) | 154 |
| FTS5 virtual tables (`platform_*_search`) | 13 |
| FTS5 shadow tables | 65 |
| `sqlite_sequence` | 1 |
| **Total `sqlite_master` tables** | **233** |
| Views | 22 |
| Triggers | 183 |
| Explicit indexes | 225 |

Which migrations move the shape since the 146-table snapshot:

- `0139` rebuilds `platform_client_registrations` and replaces the global unique
  indexes on project keys/platforms with `(project_id,id)`.
- `0140` adds `platform_compute_deployments_by_resource`; `0142` adds the
  remaining hot-path and FK-support indexes (sessions, schema jobs, notifications,
  project deletions, monitors, passkeys, proxy hostnames).
- `0144_project_metadata_secrets.sql` adds
  `platform_project_secret_backfill`, the `platform_project_plaintext_secrets`
  view and four triggers that keep the clear SMTP/LDAP password inventory current.
- `0141_jobs_events.sql` adds `platform_jobs_events`, the durable inbox for signed jobs-service callbacks.
- `0145_retention.sql` adds indexes only (outbox audit, terminal messages,
  schedule-by-message, notification age, and the other retention sweeps).

Most triggers are what makes an import *work* without a per-table importer:
sequence high-water rows, FTS term rows, search terms and the outbox.
`platform_outbox` (`0004_account_preferences.sql`) is the pivot for event
suppression: an import that fires an outbox trigger emits project events, which
fan out to **webhooks** (`0106_webhooks.sql`) and function dispatch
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
| auth-methods, policies, oauth2-provider, platform, api-key, smtp, project-variable, project-protocols, project-labels, project-preferences, project-services, project-environment | `projects-sql` | SMTP/LDAP folded into `project_metadata`, OAuth2 into `platform_project_oauth2` |
| database/table/column/index/row/document/attribute/collection (+ documentsdb, vectorsdb) | `databases-sql`, `collections-sql`, `records-sql`, `record-relations-sql` | relations are derived from rows + schema |
| bucket, file | `storage-objects` + `storage-sql` | `file_token` lines are an internal extra, not a public resource |
| function, deployment, environment-variable, site, site-deployment, site-variable | `compute-sql` (+ `site-assets`, `worker-bundle-local`, `compute-archive-local`) | |
| provider, topic, subscriber, message | `messaging-sql` | |
| webhook | `webhooks-sql` | the `projects-sql` copy in `project_metadata.webhooks` is inert (§6.1) |
| rule | `rules-sql` | |
| **backup-policy** | **none, no target table** | not modelled in D1 |
| **project-email-template** | **none, no target table** | reference stores them as files; the Worker has no custom-email-template surface |

Also importable from an internal dump but absent from the public export list, and
covered: `sessions`, `devices`, `challenges`, `presenceLogs`, `resourceTokens`
(storage file tokens), `executions` (synthesised log lines), `reviews`,
`reviewFindings`, `reviewEvents`, `reviewUsage`, `reviewLearnings`,
`reports`, `insights`, `notifications`, `usage`, `monitors`, `monitorAlerts`,
`schedules`, `transfers`, `installations`, `repositories`, `detections`,
`videos`, `videosProfiles`, `videosRenditions`, `videosCaptions`,
`videosTimelines` and `avatars` (metadata).

## 5. Coverage matrix

Status legend: **I** importer, **A** artifact mode, **D** derived (trigger/view
or rebuilt from an imported document), **R** runtime-only.

### 5.1 Phase-1 domains (covered)

| Domain | Tables | Command |
|---|---|---|
| Projects & console project | `platform_projects`, `platform_project_keys`, `platform_client_registrations`, `platform_project_oauth2` | `projects-sql` |
| Teams & memberships | `platform_teams` | `teams-sql` |
| | `platform_memberships` | `users-sql` |
| Users & security | `platform_users`, `platform_mfa` (UPDATE), `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_tokens`, `platform_oauth2_login_proofs` | `users-sql` |
| Sessions & tokens | `platform_sessions`, `platform_account_tokens`, `platform_messaging_target_sessions` | `users-sql` |
| Identities | `platform_identities`, `platform_legacy_identity_emails` | `users-sql` |
| Devices, challenges, presence | `platform_auth_devices`, `platform_passkey_challenges`, `platform_presences` | `devices-sql`, `passkey-challenges-sql`, `presences-sql` |
| Messaging | `platform_messaging_topics`, `_subscribers`, `_provider_catalog`, `_messages`, `_push_ledger` | `messaging-sql` |
| Databases | `platform_database_catalog`, `platform_collection_catalog`, `platform_collection_schema`, `platform_data_records`, `platform_record_import_parts`, `platform_record_relations` | `databases-sql` → `collections-sql` → `records-sql` (+ `record-relations-sql`) |
| Storage | `platform_storage_buckets`, `platform_storage_files`, `platform_file_tokens` | `storage-objects` → `storage-sql` |
| Compute | `platform_compute_resources`, `platform_compute_deployments`, `platform_compute_variables` (resource vars; project vars come from `projects-sql`) | `compute-sql` |
| Compute artifacts | `platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications`, `platform_compute_worker_bundles`, `platform_compute_archives`, `platform_compute_archive_parts` | `site-assets`, `worker-bundle-local`, `compute-archive-local` |
| Logs | `platform_site_logs`, `platform_function_executions` | `site-logs-sql`, `function-executions-sql` |
| Domains | `platform_proxy_rules` | `rules-sql` |
| Service wave | webhooks, videos, migration jobs, reviews, reports/insights, notifications, usage, monitors/alerts, schedules, transfers, avatars (rows), VCS, record relations | §5.2 |

### 5.2 Service wave — per table

| Table | Migration | Status | Command today |
|---|---|---|---|
| `platform_webhooks` | `0106` | **I** | `webhooks-sql` (the inert `project_metadata.webhooks` copy is separate, §6.1) |
| `platform_webhook_deliveries` | `0106` | R | produced by the outbox trigger at runtime |
| `platform_videos` | `0107` | **I** | `videos-sql` |
| `platform_video_profiles` | `0107` | **I** | `videos-sql` |
| `platform_video_renditions` | `0107` | **I** | `videos-sql` (row); artifact bytes come from `videos-objects`, which has no upload twin (§6.3) |
| `platform_video_rendition_segments` | `0107` | **I** | `videos-sql` |
| `platform_video_captions` | `0107` | **I** | `videos-sql` |
| `platform_video_caption_segments` | `0107` | **I** | `videos-sql` |
| `platform_video_timelines` | `0107` | **I** | `videos-sql` |
| `platform_video_sequences` | `0107` | **I** | `videos-sql` writes the high-water explicitly |
| `platform_migrations` | `0108` | **I** | `migrations-sql` / `migration-jobs-sql` (credentials rejected) |
| `platform_review_installations` | `0109` | **I** | `vcs-sql` and `reviews-sql` |
| `platform_review_repositories` | `0109` | **I** | `reviews-sql` |
| `platform_review_reviews` | `0109` | **I** | `reviews-sql` |
| `platform_review_findings` | `0109` | **I** | `reviews-sql` |
| `platform_review_learnings` | `0109` | **I** | `reviews-sql` |
| `platform_review_events` | `0109` | **I** | `reviews-sql` |
| `platform_review_usage` | `0109` | **I** | `reviews-sql` |
| `platform_review_sequences` | `0109` | D | per-kind high-water triggers (and `reviews-sql` carries `$sequence`) |
| `platform_reports` | `0109` | **I** | `reports-sql` / `reviews-sql` |
| `platform_insights` | `0109` | **I** | `reports-sql` / `reviews-sql` |
| `platform_notifications` | `0110` | **I** | `notifications-sql`; also produced at runtime by `notifications/producer.rs` (lazy, bounded) |
| `platform_usage_events` | `0110` | **I** | `usage-sql` (no runtime producer; ClickHouse series not exportable) |
| `platform_usage_gauges` | `0110` | **I** | `usage-sql`; also written by `workers/stats.rs` |
| `platform_monitors` | `0118` | **I** | `alerts-sql` / `monitors-sql` |
| `platform_monitor_alerts` | `0118` | **I** | `alerts-sql` / `monitors-sql` |
| `platform_monitor_sequences` | `0118` | **I** | `alerts-sql` writes the high-water |
| `platform_monitor_usage_metrics` | `0118` | R | no writer in this tree |
| `platform_monitor_probe_signals` | `0118` | R | written by `alerts/evaluate.rs`; the evaluator is implemented but not scheduled |
| `platform_schedules` | `0111` | **I** | `schedules-sql` |
| `platform_project_transfers` | `0111` | **I** | `project-transfers-sql`; claimability caveat §6.5 |
| `platform_vcs_installations` | `0112` | **I** | `vcs-sql` |
| `platform_vcs_repositories` | `0112` | **I** | `vcs-sql` |
| `platform_vcs_detections` | `0112` | **I** | `vcs-sql` |
| `platform_vcs_state_locks` | `0112` | R | one-time OAuth/receipt claims |
| `platform_vcs_jobs` | `0112` | R | durable webhook/build fan-out |
| `platform_worker_jobs` | `0119` | R | scheduler bookkeeping |
| `platform_messaging_target_sequences` | `0101` | D | trigger on `platform_users.account_profile.targets` |
| `platform_user_photos` | `0105` | **I** | `avatars-sql` (row) + `avatars-objects` (manifest, no upload twin), §6.2 |
| `platform_team_photos` | `0105` | **I** | `avatars-sql` (row) + `avatars-objects` (manifest, no upload twin), §6.2 |

**Console.** The console tenant is a `platform_projects` row (`projects-sql`,
with `project_metadata` carrying SMTP, LDAP, labels, prefs, protocols and the
legacy webhook array), project numbering is `platform_project_sequence` (D), and
every console-only service table now has an importer:
`platform_project_transfers`, `platform_schedules`, `platform_notifications`,
`platform_reports`/`platform_insights`, and the VCS install/repository rows.

**S3.** No tables of its own: `crates/fullboard/worker/src/s3.rs` reads and writes
`platform_storage_buckets` / `platform_storage_files` / R2, so
`storage-objects` + `storage-sql` already cover S3 objects. Nothing to import.

### 5.3 Derived tables (15) — no importer needed

Allocator/high-water tables backfilled by their own migration and advanced by
`AFTER INSERT` triggers: `platform_catalog_sequences` (0011),
`platform_compute_deployment_sequences` (0056), `platform_compute_sequences`
(0045), `platform_messaging_message_sequences` (0069),
`platform_messaging_provider_sequences` (0068),
`platform_messaging_sequences` (0066), `platform_messaging_target_sequences`
(0101), `platform_project_sequence` (0057), `platform_record_sequences` (0010),
`platform_review_sequences` (0109), `platform_team_sequences` (0021),
`platform_user_sequences` (0020). An import that preserves `$sequence` needs no
extra step; this is also why several importers can omit it (the trigger
allocates one).

Two more tables are derived rather than imported:

- `platform_function_schedules` (0046) is rebuilt from the imported function
  document by triggers; `platform_function_schedule_config` is a view over it.
  Do not import it as a second source of truth — `platform_schedules`
  (`schedules-sql`) is the console table.
- `platform_identity_email_owners` (0104) is maintained by triggers on
  `platform_identities` / `platform_legacy_identity_emails`; the importers write
  those source tables and the guard/backfill follows. Pre-existing conflicts are
  recorded once in `platform_identity_email_conflicts` by the migration.
- `platform_project_secret_backfill` (0141) is written by the migration's
  backfill and kept current by triggers on `platform_projects`;
  `project-secrets-sql` rewrites the metadata and the trigger drops the row.

### 5.4 Runtime-only tables (61)

Queue/lease/token state: `platform_auth_attempts`, `platform_jwt_session_owners`,
`platform_session_refresh`, `platform_oauth2_flows`, `platform_oidc_jwks`,
`platform_presence_holds`, `platform_outbox`, `platform_event_log`,
`platform_realtime_acl`, `platform_function_event_origins`,
`platform_function_event_payloads`, `platform_function_jobs`,
`platform_function_input_gc`, `platform_team_invite_mail`,
`platform_worker_jobs`, `platform_schedule_claims`,
`platform_passkey_handles`.

In-flight uploads/builds: `platform_storage_parts`, `platform_storage_gc`,
`platform_storage_upload_gc`, `platform_compute_uploads`,
`platform_compute_upload_parts`, `platform_compute_build_intents`,
`platform_compute_build_objects`, `platform_s3_uploads`.

Transactions and query staging: `platform_transactions`,
`platform_transaction_operations`, `platform_transaction_baselines`,
`platform_transaction_patches`, `platform_transaction_upsert_inputs`,
`platform_transaction_upsert_specs`, `platform_transaction_numeric_specs`,
`platform_transaction_operator_fences`,
`platform_transaction_upsert_resolved_inputs`, `platform_transaction_relations`,
`platform_transaction_nested_specs`, `platform_transaction_views`,
`platform_record_batch`, `platform_record_delete_plan`,
`platform_record_operator_rows`, `platform_record_operator_runs`.

Caches, expandable state and operator ledgers: `platform_list_cache`,
`platform_schema_jobs`, `platform_proxy_hostnames` (Cloudflare claim state;
`rules-sql` consults it), `platform_mqtt_connections`/`_cursors`/`_rates`,
`platform_messaging_delivery_plans`/`_recipients`/`_mqtt_users`,
`platform_messaging_mqtt_publications`, `platform_webhook_deliveries`,
`platform_vcs_jobs`/`platform_vcs_pkce`/`platform_vcs_state_locks`,
`platform_monitor_usage_metrics`, `platform_monitor_probe_signals`,
`platform_project_deletions`, `platform_jobs_events`, `platform_account_keys`, `platform_identity_email_conflicts` (populated once
by the `0104` backfill and kept for operator review).

## 6. Gaps that remain in the import surface

These are not missing tables; they are data the SQL modes cannot carry. Each one
is a cutover data-loss bug independent of the importer coverage above.

### 6.1 Webhooks live in two places

`projects-sql` keeps the reference project's embedded `webhooks` array in
`platform_projects.project_metadata.webhooks`, with `secret` and `authPassword`
blanked (`src/projects.rs`), and the project model still serves that array
(`crates/fullboard/worker/src/project/model.rs:278`). The operational endpoints
read `platform_webhooks` (`crates/fullboard/worker/src/webhooks.rs`). The table
now has an importer, but it is a **separate step**: run `webhooks-sql`, or the
project document lists webhooks that do not exist and every integration stops
with no error. Run it last (§8) so historical imports do not deliver old events
to freshly imported endpoints.

### 6.2 Avatar objects: manifest exists, upload applier does not

`avatars-sql` writes `platform_user_photos` / `platform_team_photos` (photo id,
MIME type, size, update time) and `avatars-objects` now produces the matching R2
manifest: it opens each blob once, checks size, magic-byte MIME and the
project-namespaced key `{project}/avatars/{users,teams}/{owner}/{photo}`, and
writes `objects.jsonl` plus coverage. The remaining gap is the **applier**: unlike
`site-assets`/`worker-bundle`/`compute-archive`, `avatars-objects` has no
`-local` twin, so the operator must upload the manifest to the `AVATARS` bucket
(or `FILES` when `AVATARS` is unbound) before the rows are useful. Until then
`GET /v1/avatars/photo` falls through to generated initials, silently.

Manifest contract and key rules: [`media-import.md`](media-import.md).

### 6.3 Video artifacts: manifest exists, upload applier does not

`videos-sql` writes the eight `platform_video_*` tables, including rendition,
caption, caption-segment, rendition-segment and timeline rows. Those rows carry
R2 paths; `videos-objects` now produces the manifest for the bytes (HLS segments,
VTT captions, tile sheets), keyed under `videos/{project}/…` with SHA-256 per
object. As with avatars, there is no `-local` twin: the operator uploads the
manifest. Until then playback lists a ready video but returns 404 when the user
presses play. `storage-objects` covers the **source file** only; it is an ordinary
storage file, not a video artifact.

The importer deletes the exact outbox/delivery rows its inserts generate, so it
no longer sprays `videos.<id>.create` events. Apply it with the instance closed
to writes; a worker draining the outbox between the INSERT and its DELETE is the
only way an event still escapes.

Manifest contract and key rules: [`media-import.md`](media-import.md).

### 6.4 `reviewChats` has no table and no importer

`reviewChats` is the one reference resource with neither a D1 table nor an
importer. `platform_review_usage` can hold usage rows, but a chat transcript has
nowhere to go; `POST …/usage` returns `404 review_chat_not_found` because no
webhook queues a chat. Either add the table plus a `reviews-sql` line shape, or
accept the loss explicitly in the cutover report.

### 6.5 Imported transfers are not claimable until reissued

`project-transfers-sql` preserves id, teams, status and expiry, and seals a
secret three ways:

- a platform sealed envelope is accepted verbatim;
- a reference `aes-128-gcm` envelope is opened with its historical
  `_APP_OPENSSL_KEY_V<n>` and resealed with the current key;
- the literal `sealed:unavailable` (or `{"unavailable":true}`) is stored as a
  placeholder.

The reference export normally **cannot** expose the plaintext transfer secret, so
the third case is the common one. `transfers.rs` opens `sealed_secret`, falls back
to the legacy `secret` column and clears it after a successful open; the
placeholder is not a valid envelope, so a claim fails. **A project transfer
imported with `sealed:unavailable` must be reissued from the sender** (delete and
create it again) before the recipient can claim it. The TTL (`expire`) is
caller-supplied and checked on read, so past-window rows are rejected as expired.

### 6.6 Messaging target order depends on the export

`platform_messaging_target_sequences` is seeded by a trigger from
`account_profile.targets[].$sequence` (`0101_target_sequences.sql`). If the JSONL
omits `$sequence`, the trigger allocates from array position — correct only if the
export preserved array order. The fixture
`fixtures/messaging-target-sequence-users.jsonl` proves the ordered case; there is
no rejection for the unordered case, and D1 cannot tell the two apart.

## 7. Remaining gap matrix

| Missing piece | Reference source | Today | Proposed | Order | Notes |
|---|---|---|---|---|---|
| Media upload applier | `_photos/…`, `_photos_teams/…`, `videos/{projectId}/…` | `avatars-objects`/`videos-objects` write `objects.jsonl`; no `-local` twin uploads it | an applier that verifies each digest and PUTs to `AVATARS`/`FILES`/`VIDEOS`, then marks the manifest applied | after the matching SQL importer | [`media-import.md`](media-import.md); `import-manifest` only freezes/verifies D1 checksums |
| Review chats | project `reviewChats` | no table, no importer | new table + `reviews-sql` line shape (or documented drop) | after reviews | §6.4 |
| Claimable transfer secrets | platform `transfers.secret` | sealed/`sealed:unavailable`; claim fails on the placeholder | reissue the transfer, or export a reference envelope | after teams + projects | §6.5 |

`platform_record_relations`, `alertsUnsubscribed`, avatar/video object **manifests**
and the SMTP/LDAP secret backfill are **no longer gaps**:
`record-relations-sql` (and the tail of `records-sql`) derives junction rows,
`users-sql` writes `platform_users.alerts_unsubscribed`, `avatars-objects`/
`videos-objects` emit the media manifests, and `project-secrets-sql` seals the
credentials with migration `0144`.

## 8. Import order

Ordering constraints come from the FKs in `crates/fullboard/worker/migrations`
and from the trigger fan-out. Apply each phase only after the previous one has
been verified; the database must be closed to writes (the reference RFC already
requires "accès publics fermés", `rfc/migration-rust-cloudflare.md:290`).

```
0.  apply the full migration set (schema only, no data)
1.  projects-sql                             projects, keys, platforms, oauth2, project vars
    project-secrets-sql                      seal SMTP/LDAP clear passwords (0144)
2.  teams-sql      × console, then projects  teams
3.  users-sql      × console, then projects  users, memberships, sessions, MFA, passkeys, targets
4.  devices-sql, passkey-challenges-sql, presences-sql
5.  messaging-sql                            needs users (targets) and providers
6.  compute-sql                              functions/sites/deployments/vars
    worker-bundle-local, compute-archive-local
7.  rules-sql                                needs deployments for deployment rules
8.  databases-sql → collections-sql → records-sql
    record-relations-sql                     re-derives junctions; records-sql already does it
    transactions-sql                         open transactions; needs their collections
9.  storage-objects → storage-sql            R2 first, then rows
10. site-assets
11. site-logs-sql, function-executions-sql
12. vcs-sql                                  needs projects + compute resource ids
13. reviews-sql / reports-sql                needs vcs install/repositories (shared rows)
14. videos-objects → upload → videos-sql   manifest, R2 PUT, then rows; rows delete
                                            their own outbox events
15. avatars-objects → upload → avatars-sql  manifest, R2 PUT, then rows
16. alerts-sql (monitors-sql)                needs teams for notify roles
17. schedules-sql                            needs functions/sites/messages
18. notifications-sql                        needs users/teams for recipients
19. usage-sql                                optional history; no runtime producer
20. migrations-sql                           history only; never export credentials
21. project-transfers-sql                    expires quickly; reissue if the secret is unavailable
22. webhooks-sql                             LAST: imported webhooks must not exist while
                                             earlier phases can emit events
```

Why `webhooks-sql` is last and not first: `platform_webhook_deliveries` is filled
by an `AFTER INSERT ON platform_outbox` trigger (`0106_webhooks.sql`). A phase
that fires an outbox trigger would queue deliveries for *historical* events to
freshly imported webhooks. Existing importers stay silent on purpose:
`storage-sql` writes tokens with `legacy = 1` (`0015_file_tokens.sql`, trigger
guarded on `legacy = 0`), buckets with `policy_revision = 0` (`0013_storage.sql`),
and `users-sql` writes users/sessions without the `native_registration` /
`native_session` flags (`0017_identity.sql`). `videos-sql` suppresses its own
events by deleting the exact outbox/delivery rows; keep webhooks last anyway.

## 9. Validation expectations for every new importer

Modelled on the existing ones (`src/users.rs`, `src/records.rs`, `src/storage.rs`,
`src/services.rs`):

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
   masked-only secret (`httpPass`, `personalAccessToken`, a transfer secret) is
   accepted only as `sealed:unavailable` and must be reported as **rotation
   required**, not silently written empty.
7. **Event suppression** — follow the existing guard-column pattern
   (`legacy = 1` for file tokens, `policy_revision = 0` for buckets,
   `native_registration` / `native_session` for users and sessions) or delete the
   exact rows the insert generated, as `videos-sql` does. Do not drop triggers
   around the import.
8. **Size** — keep the 100 000-byte statement and 2 000 000-byte value caps;
   reject with the record number.
9. **Determinism** — sort statements by sequence then id so two runs of the same
   file produce byte-identical SQL (the existing importers sort).

## 10. Rollback expectations

- Importers emit **no transaction wrapper**. A phase applied as one `d1 execute`
  is atomic only if the caller passes it as one batch; a large phase split into
  chunks leaves a partial state.
- Re-running the same file must converge (upsert + delete-stale children). That is
  true for the multi-child importers (`projects`, `users`, `collections`,
  `messaging`, `reviews`, `vcs`, `videos`, `avatars`, `alerts`, `schedules`,
  `record-relations`).
- Re-running against a **live** database is *not* safe for `users-sql`: it deletes
  and re-inserts memberships/sessions from the export, discarding anything created
  after the dump. State this in each importer's usage text and keep the reference
  rule: import into a closed/prepared D1 only.
- Rollback = restore the pre-import D1 backup (`ops.rs` has no inverse command;
  `maintenance` only prunes expired rows). The practical rollback path is
  `freeze-candidate`/`verify-candidate` on an empty state plus re-import, which is
  what `crates/fullboard/migration/src/candidate.rs` already supports.
- Every new importer needs a proof fixture in the style of
  `fixtures/*-proof.mjs` asserting **counts and ordering**, and a candidate-side
  proof that applies the generated SQL to a fresh Miniflare D1 and reads the rows
  back through the HTTP surface.

## 11. Top risks in the remaining surface

1. **The media manifest has no applier.** `avatars-objects` and `videos-objects`
   produce a verified upload plan, but nothing PUTs it to R2; until the operator
   does, the rows import cleanly and only the rendered media is missing.
   ([`media-import.md`](media-import.md))
2. **Video rows without uploaded artifacts.** `videos-sql` marks a video ready
   while renditions/captions point at R2 keys that the manifest lists but no
   applier wrote; playback fails after the console already lists it.
3. **Imported transfers cannot be claimed** when the export carried
   `sealed:unavailable`; recipients must ask the sender to reissue. (§6.5)
4. **Webhooks are a separate step.** `projects-sql` alone leaves the project
   document advertising webhooks that do not exist; skipping `webhooks-sql` stops
   every integration without an error. (§6.1)
5. **Review chats are lost.** No table, no importer, no API path to recreate.
   (§6.4)
6. **Messaging target order is export-dependent.** An unordered export silently
   changes recipient order. (§6.6)
7. **Video event suppression is a delete, not a guard.** A worker draining the
   outbox between INSERT and DELETE can still deliver historical `videos.*`
   events; the import must run with the instance closed to writes.
8. **`project-secrets-sql` needs the instance key.** A missing or placeholder
   `_APP_OPENSSL_KEY` aborts before any SQL is written; a clear password that is
   not exported stays clear until a later run sees the row. Run it after
   `projects-sql` and before serving traffic.
9. **`migrations-sql` history is not an audit archive.** It keeps `response` only
   and rejects `credentials`; skipping it costs history, not correctness, and
   importing credentials is forbidden.

## Appendix A — reconciliation of the 154 tables

| Status | Count | Origin |
|---|---:|---|
| Written by a `*-sql` mode | 72 | §2 |
| Written by an artifact mode | 6 | §2 |
| Derived (trigger/view/document) | 15 | §5.3 |
| Runtime-only | 61 | §5.4 |
| **Total** | **154** | 154 `STRICT` application tables after replaying 131 files |

The 13 FTS5 virtual tables and their 65 shadow tables are indexes, not data to
import; they are rebuilt by triggers from the imported rows.

## Appendix B — commands that were checked and are not import gaps

The usage string in `main.rs` lists 64 modes; 22 of the non-data ones are
operator or evidence surfaces:

- `maintenance`, `queue-count-failed`, `queue-count-processing`,
  `queue-count-success`, `queue-retry`, `stats-resources`, `usage-setup`, `vars`,
  `doctor` are operator surfaces, not data importers.
- `files`, `contracts`, `graphql-contracts`, `runtime-contracts`,
  `runtime-catalog`, `parity-http`, `parity-realtime`, `realtime-proof`,
  `proxy-edge-proof`, `oauth2-provider-proof`, `freeze-candidate`,
  `verify-candidate` produce or compare evidence; none writes application data.
- `oidc-mock-jwk` writes a JWKS fixture, not a table.
- `import-manifest`/`verify-import` freeze and compare D1 table checksums.

Counts: 31 accepted `*-sql` names + 9 artifact names + 2 manifest modes + 22
operator/evidence modes = 64.