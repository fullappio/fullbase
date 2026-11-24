# D1 data model and persistence model

This document describes the schema applied by the Rust Worker in
`crates/fullboard/worker/migrations/`, the persistence conventions behind it, and the
lifecycle of the rows the Worker writes. It is a schema/persistence reference, not an HTTP
or product-coverage document.

The Worker has a single D1 binding, `PLATFORM` (`crates/fullboard/worker/wrangler.toml`). The
same database holds every project, user, database record, file metadata row and scheduled-task
ledger. There is no per-tenant database and no schema-level row-level security: `project_id` is
the tenant key, enforced by application queries and, where present, by composite foreign keys.

Audit snapshot: 2026-11-24T23:20Z, working tree including untracked migrations. The migration
directory is under active development; re-run the counts if files change.

Counts below were derived by applying all migration files in filename order to a temporary
SQLite 3.45.1 database with FTS5 enabled. The current set applies cleanly. The numbers describe
the current `migrations/` directory, not the older snapshot in `docs/deployment.md`.

## 1. At a glance

| Measure | Value |
|---|---:|
| Migration files | 123 (`0001_platform.sql` … `0138_worker_schedules.sql`) |
| Logical application tables | 151 |
| FTS5 virtual tables | 13 (64 additional shadow tables) |
| Views | 21 |
| Triggers | 178 |
| Explicit indexes | 190 |
| Columns across logical tables | 1,369 |
| `STRICT` logical tables | 151 of 151 |
| Logical tables with `project_id` | 139 of 151 |
| Foreign-key constraints | 278 |
| `ON DELETE CASCADE` constraints | 274 |
| `ON DELETE SET NULL` | 2 |
| `ON DELETE RESTRICT` | 1 |
| Widest table | `platform_monitors`, 43 columns (D1 limit is 100) |

The 13 FTS5 tables are real tables in `sqlite_master`. Twelve are contentful and create five
shadow tables each (`_data`, `_idx`, `_content`, `_docsize`, `_config`); `platform_record_search`
is external-content since `0132_record_search_index.sql` and creates four (no `_content`). That
is why a raw SQLite inventory reports 215 non-virtual table objects (151 application tables + 64
FTS shadow tables) and 228 table objects in total, while the logical model has 151 tables.

Every logical table is `STRICT`. `0131_relation_integrity.sql` rebuilt
`platform_record_relations` (created by `0093_record_relations.sql`) as `STRICT` with five
cascading foreign keys, and `0134_relation_validation.sql` rejects a relation that names a
missing record. See [Schema risks](#63-schema-risks).

## 2. Migration inventory by domain

The "primary" assignment below gives each migration file one domain for counting. Several files
touch more than one domain (for example `0002_sessions.sql` adds project columns and creates
`platform_users`); the domain sections that follow describe the overlap.

| Domain | Primary migrations | Tables | Views | FTS5 |
|---|---|---:|---:|---:|
| Projects and tenancy | `0001_platform.sql`, `0024_graphql.sql`, `0033_project_keys.sql`, `0034_project_platforms.sql`, `0035_proxy_rules.sql`, `0036_proxy_hostnames.sql`, `0037_proxy_hostname_ownership.sql`, `0058_project_oauth2.sql`, `0111_project_platform.sql`, `0138_worker_schedules.sql` | 11 | 3 | 2 |
| Users, sessions and teams | `0002_sessions.sql`, `0003_account_profile.sql`, `0017_identity.sql`, `0018_mfa.sql`, `0019_session_jwt_ownership.sql`, `0020_users_catalog.sql`, `0021_teams.sql`, `0025_email_tokens.sql`, `0026_email_login_tokens.sql`, `0027_account_tokens.sql`, `0028_blocked_account_tokens.sql`, `0029_external_identities.sql`, `0030_auth_devices.sql`, `0031_project_settings.sql`, `0032_passkey_ceremonies.sql`, `0059_session_provider_credentials.sql`, `0060_oidc_native.sql`, `0061_oauth2_session_refresh.sql`, `0062_oauth2_browser_flows.sql`, `0063_oauth2_login_proofs.sql`, `0064_oauth2_pkce.sql`, `0065_oauth2_oidc_endpoints.sql`, `0104_identity_email_ownership.sql`, `0105_avatar_photos.sql` | 27 | 4 | 3 |
| Databases, collections and records | `0006_database_catalog.sql`, `0007_catalog_order.sql`, `0008_collection_catalog.sql`, `0009_data_records.sql`, `0010_record_writes.sql`, `0011_catalog_writes.sql`, `0012_schema_jobs.sql`, `0093_record_relations.sql`, `0099_list_cache.sql`, `0103_record_query_operators.sql`, `0131_relation_integrity.sql`, `0132_record_search_index.sql`, `0134_relation_validation.sql` | 11 | 0 | 1 |
| Transactions and mutation journals | `0075_record_create_batches.sql`, `0077_record_mutation_batches.sql`, `0078_record_batch_snapshots.sql`, `0079_transactions.sql`, `0080_transaction_validation.sql`, `0081_transaction_mutations.sql`, `0082_transaction_numeric_changes.sql`, `0083_transaction_upserts.sql`, `0084_transaction_bulk_creates.sql`, `0085_transaction_query_mutations.sql`, `0086_transaction_bulk_upserts.sql`, `0087_transaction_operation_batches.sql`, `0088_transaction_unit_upserts.sql`, `0089_transaction_numeric_specs.sql`, `0090_filtered_record_operators.sql`, `0091_transaction_operator_patches.sql`, `0092_transaction_operator_upserts.sql`, `0094_transaction_relations.sql`, `0095_transaction_nested_documents.sql`, `0096_transaction_nested_updates.sql`, `0098_record_delete_plan.sql`, `0133_record_batch_previous.sql` | 16 | 0 | 0 |
| Outbox and realtime | `0004_account_preferences.sql`, `0005_event_delivery.sql`, `0022_realtime.sql`, `0023_presences.sql`, `0074_typed_record_realtime.sql`, `0076_realtime_upserts.sql`, `0097_realtime_peer_updates.sql`, `0130_outbox_autoincrement.sql` | 5 | 0 | 0 |
| Storage | `0013_storage.sql`, `0014_storage_multipart.sql`, `0015_file_tokens.sql`, `0016_storage_previews.sql`, `0136_storage_upload_envelope.sql` | 6 | 0 | 0 |
| Messaging and MQTT | `0066_messaging_topics.sql`, `0067_messaging_target_sessions.sql`, `0068_messaging_providers.sql`, `0069_messaging_messages.sql`, `0070_messaging_message_dispatch.sql`, `0071_messaging_delivery_plans.sql`, `0072_messaging_push_ledger.sql`, `0073_mqtt_sessions.sql`, `0100_messaging_delivery_metrics.sql`, `0101_target_sequences.sql` | 17 | 3 | 4 |
| Compute, deployments, functions and sites | `0038_compute_deployment_catalog.sql` … `0056_compute_deployment_sequences.sql` (19 files; all numbers 0038–0056) | 22 | 3 | 1 |
| Console, usage and alerts | `0057_console_project_catalog.sql`, `0110_notifications_usage.sql`, `0114_console_admin.sql`, `0118_alerts.sql`, `0119_worker_jobs.sql`, `0137_worker_cron.sql` | 10 | 2 | 2 |
| Service modules | `0106_webhooks.sql`, `0107_videos.sql`, `0108_migrations.sql`, `0109_reviews.sql`, `0112_vcs.sql` | 26 | 6 | 0 |
| **Total** | 123 files | **151** | **21** | **13** |

`0105_avatar_photos.sql` is assigned to users above because its two tables are keyed by user and
team. The service-module count in the last row therefore does not include avatars.
`0111_project_platform.sql` is counted under projects, and `platform_video_profiles` is
counted in the projects row. `0135_cleanup_indexes.sql` adds indexes only, across sessions,
storage, transactions, usage, messaging, compute and notifications, so it is counted in the file
total but assigned to no domain row: the rows list 122 of the 123 files.

## 3. Domain details

### 3.1 Projects and tenancy

**Tables (10):** `platform_projects`, `platform_project_keys`,
`platform_project_sequence`, `platform_project_oauth2`, `platform_client_registrations`,
`platform_proxy_rules`, `platform_proxy_hostnames`, `platform_project_transfers`,
`platform_schedules`, `platform_oidc_jwks`.

**Views (3):** `platform_registered_hosts`, `platform_proxy_rule_views`,
`platform_proxy_hostname_reservations`.

**FTS5 (2):** `platform_projects_search`, `platform_proxy_rules_search`.

- `platform_projects` is the tenant root: `id TEXT PRIMARY KEY`, with flags and JSON policy
  columns added across `0001`, `0002`, `0009`, `0017`, `0018`, `0021`, `0024` and `0031`.
  `services`, `auth_policy`, `platform_hosts` and `project_metadata` are JSON objects/arrays
  guarded by `json_valid`/`json_type` checks. `sessions_invalidated_at_ms` supports project-wide
  session revocation. `0001_platform.sql` seeds the special `console` project row.
- `platform_project_keys` uses `PRIMARY KEY (project_id, secret_digest)` with the secret digest
  constrained to 64 characters; `0033_project_keys.sql` adds a nullable unique `id`, a profile
  JSON, a sealed secret and an `ephemeral` flag with an expiry index. Keys cascade with the
  project.
- `platform_project_oauth2` is one row per project (`project_id` PK), with sealed settings.
- `platform_project_sequence` is a singleton (`singleton=1`) high-water mark for the console
  project catalog. `platform_client_registrations` stores platform hosts/documents with a
  project FK; triggers maintain `platform_projects.platform_hosts` and a
  `project_metadata.platformsRevision`. The `platform_registered_hosts` view folds at most 1,000
  registrations per project (`0034_project_platforms.sql`).
- `platform_proxy_rules` uses a global `sequence` PK, a globally unique `id` and a globally
  unique lowercase `domain`. Its JSON `document` is constrained to agree with the flat `id`,
  `domain`, `status` and `type` columns. `platform_proxy_hostnames` is keyed by `domain` and is
  deliberately not project-FKed: a hostname must outlive a deleted rule/project until the edge
  releases it. Lease/claim/delete sequencing lives in triggers from `0036` and `0037`.
- `platform_project_transfers` (`0111_project_platform.sql`) stores a transfer secret and
  expiry; it is project-FKed but has no TTL sweep. `platform_schedules` stores generic
  function/execution/message schedules with a soft `resource_id` and `resource_type`, no FK.
  `0138_worker_schedules.sql` keeps the consumer's claim state in `platform_schedule_claims`
  (`next_due_ms`, `lease_token`/`lease_until_ms`, `revision` and the failure fields), cascaded
  with its schedule; `0135_cleanup_indexes.sql` adds the `platform_schedules_active` lookup.
- `platform_oidc_jwks` is global, keyed by issuer URL, not project-scoped; it is a shared JWKS
  cache with `expires_at_ms`, `refresh_after_ms` and a lease.

**Key triggers:** `platform_project_catalog_insert`, `platform_project_catalog_rename`,
`platform_project_catalog_delete`, `platform_project_catalog_import_sequence`,
`platform_client_registration_inserted`/`_updated`/`_deleted`,
`platform_proxy_rule_reserves_hostname`, `platform_proxy_rule_provisions_hostname`,
`platform_proxy_rule_adopts_hostname`, `platform_proxy_rule_transfers_hostname`,
`platform_proxy_rule_removes_hostname`, `platform_proxy_rule_ownership_inserted`, and the
proxy-rule FTS insert/update/delete triggers.

**Lifecycle/cascade:** deleting a project cascades every project-FKed table (the large majority
of the model). `platform_project_catalog_delete` (`0057_console_project_catalog.sql`) blanks and
marks dispatched the project's `platform_outbox` rows instead of deleting them, so the outbox
rowids remain stable. `platform_proxy_rule_removes_hostname` marks the hostname for remote
deletion; `workers/certificates.rs` only removes local orphan rows that never reached an edge.

**Gaps:** `platform_proxy_hostnames`, `platform_project_transfers` and the global
`platform_oidc_jwks` have no project FK or project-delete cleanup beyond the hostname trigger.
The project catalog's 1,000-registration cap is a local view limit, not a D1 constraint.

### 3.2 Users, sessions, teams and identity

**Tables (24):** `platform_users`, `platform_user_sequences`, `platform_sessions`,
`platform_session_refresh`, `platform_jwt_session_owners`, `platform_legacy_identity_emails`,
`platform_identities`, `platform_auth_attempts`, `platform_auth_devices`, `platform_mfa`,
`platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_handles`,
`platform_passkey_challenges`, `platform_passkey_tokens`, `platform_account_tokens`,
`platform_oauth2_flows`, `platform_oauth2_login_proofs`, `platform_teams`,
`platform_memberships`, `platform_team_sequences`, `platform_team_invite_mail`,
`platform_user_photos`, `platform_team_photos`.

**Views (4):** `platform_identity_emails`, `platform_login_proofs`,
`platform_team_role_grants`, `platform_users_search_terms`.

**FTS5 (3):** `platform_users_search`, `platform_teams_search`, `platform_memberships_search`.

- `platform_users` uses `PRIMARY KEY (project_id, id)`. `account_profile` is a JSON object that
  carries name, phone, e-mail verification state, targets and other reference-model fields;
  `email`, `password_hash`, `password_algorithm`, `password_options`, `password_history`,
  `prefs`, `membership_roles`, `source_sequence` and `alerts_unsubscribed` are flat columns added
  by `0017`, `0020` and `0114`. E-mail is lowercased by the app and has a partial unique index;
  phone has a unique expression index on `json_extract(account_profile,'$.phone')`. The FTS
  triggers read the e-mail, name and phone from the row.
- `platform_user_sequences` is one high-water row per project; `platform_users_assign_sequence`
  and `platform_users_advance_sequence` preserve imported `$sequence` values and allocate the
  next value for local writes.
- `platform_sessions` uses `PRIMARY KEY (project_id, user_id, id)` and
  `UNIQUE (project_id, user_id, secret_digest)`; the secret is stored only as a digest. The
  `platform_session_started` trigger emits the session-create outbox row, clears a matching
  registration nonce, replaces a session on the same device, and enforces the project's
  `maxSessions` policy by deleting the oldest excess sessions. A cascade from the user removes
  sessions; `platform_session_refresh` and `platform_jwt_session_owners` are the refresh and
  ownership side tables.
- `platform_jwt_session_owners` is intentionally global (`session_id` PK) and survives session
  deletion so an old JWT cannot become valid in another project. `ambiguous=1` records a
  session id that existed in multiple projects.
- `platform_legacy_identity_emails` remains after `0029_external_identities.sql` renamed the old
  table; `platform_identity_emails` is now a view unioning that table and lowercased
  `platform_identities.provider_email`.
- `platform_identities` uses `PRIMARY KEY (project_id, id)` and
  `UNIQUE (project_id, provider, provider_uid)`, with a check that provider tokens are not
  duplicated into the JSON response. It cascades with the user.
- `platform_auth_attempts`, `platform_auth_devices`, `platform_mfa`, `platform_mfa_challenges`,
  `platform_passkeys`, `platform_passkey_handles`, `platform_passkey_challenges`,
  `platform_passkey_tokens`, `platform_account_tokens`, `platform_oauth2_flows` and
  `platform_oauth2_login_proofs` are all user/project-scoped and most cascade with the user.
  `platform_auth_devices` is project-FKed but not user-FKed; its active user/session columns are
  cleared by the session-delete trigger.
- `platform_teams` uses `PRIMARY KEY (project_id, id)` and cascades with the project;
  `platform_memberships` has `UNIQUE (project_id, team_id, user_id)` and cascades with both team
  and user. `platform_team_sequences` preserves team/membership `$sequence`.
  `platform_team_invite_mail` is one retry row per membership and cascades with the membership.
  `platform_team_role_grants` is the authorization view over confirmed memberships; it emits
  `member:`, `team:` and `team:<id>/<role>` grants.
- `platform_user_photos` and `platform_team_photos` (`0105_avatar_photos.sql`) are side tables
  keyed by owner, cascading with user/team. The bytes are in R2, not D1.

**Key triggers:** `platform_user_registered`, `platform_user_prefs_updated`,
`platform_users_assign_sequence`, `platform_users_advance_sequence`,
`platform_users_search_insert`/`_update`/`_delete`, `platform_session_started`,
`platform_jwt_session_owner_insert`, `platform_auth_devices_clear_session`,
`platform_auth_devices_extend`, `platform_mfa_initialize`,
`platform_account_tokens_contact_changed`, `platform_account_tokens_password_changed`,
`platform_passkey_registration_removed`, `platform_passkey_registration_replaced`,
`platform_passkey_tokens_user_disabled`, `platform_teams_assign_sequence`,
`platform_teams_advance_sequence`, `platform_memberships_assign_sequence`,
`platform_teams_search_*`, `platform_memberships_search_*`,
`platform_team_invites_invalidate`, `platform_oauth2_proofs_access_changed`.

**Lifecycle/cascade:** deleting a user removes sessions, identities, MFA, passkeys, tokens,
memberships, presences, messaging subscribers/targets and photos. Deleting a team removes
memberships, invite mail and the team photo row. Removing a membership changes the role-grant
view immediately; file/data authorization re-reads it on the next request.

**Gaps:** `platform_jwt_session_owners` is retained after user/project deletion by design, and
`platform_legacy_identity_emails` is retained for imported legacy identities. Neither has a
cleanup policy.

### 3.3 Databases, collections, records and relations

**Tables (10):** `platform_database_catalog`, `platform_collection_catalog`,
`platform_collection_schema`, `platform_catalog_sequences`, `platform_schema_jobs`,
`platform_data_records`, `platform_record_sequences`, `platform_record_import_parts`,
`platform_record_relations`, `platform_list_cache`.

**FTS5 (1):** `platform_record_search`. There are no views in this domain.

- `platform_database_catalog` uses `PRIMARY KEY (project_id, id)`, a `type` check
  (`legacy`, `tablesdb`, `documentsdb`, `vectorsdb`) and a JSON `response`; `source_sequence`
  gives the imported order.
- `platform_collection_catalog` uses `PRIMARY KEY (project_id, database_id, id)` and cascades
  from the database. `platform_collection_schema` uses
  `PRIMARY KEY (project_id, database_id, collection_id, kind, key)` with
  `kind IN ('attribute','index')`, a JSON `definition`/`detail`, a `validation` JSON and a
  `mutation_token`. It cascades from the collection. `platform_schema_revision_*` triggers bump
  `platform_collection_catalog.schema_revision` on schema insert/update/delete; schema jobs are
  queued in `platform_schema_jobs` and deleted once applied.
- `platform_data_records` is the single shared table for every project, database and collection:
  `PRIMARY KEY (project_id, database_id, collection_id, id)`, a JSON `response`, a
  `source_sequence`, and a `mutation_token` used to guard event publication. The FK cascades
  from `platform_collection_catalog`. There is no physical table per collection; the
  `platform_record_order` index covers
  `(project_id, database_id, collection_id, source_sequence, id)`.
- `platform_record_sequences` keeps the per-collection high-water mark and is updated by insert
  and `source_sequence` update triggers. `platform_record_import_parts` stages a record whose SQL
  literal exceeds the D1 statement-size limit; it is keyed by digest/position and cascades from
  the collection. It has no runtime producer in this Worker; it exists for the importer.
- `platform_record_relations` stores relationship edges with an eight-column composite PK
  (`project_id`, `database_id`, parent collection/key/id, child collection/key/id), a child
  lookup index, and no foreign keys. It is **the only non-`STRICT` table** and is cleaned by
  explicit statements in `records/writes` and `catalog_writes`, not by cascade.
- `platform_list_cache` (`0099_list_cache.sql`) stores cached list halves keyed by
  `(project_id, cache_key)`; a row is either `documents` or `total`, never both. The key hashes
  project, database, collection, family, roles, privilege, exact query list, includeTotal,
  schema revision and collection permissions/documentSecurity. Rows cascade with the project;
  the expiry index drives the sweep. Record writes intentionally leave old cache rows in place,
  so lists may serve stale data until the TTL elapses; schema/permission changes move callers to
  new keys and catalog writes also delete the affected cache rows.
- `platform_record_search` (`0103_record_query_operators.sql`, rebuilt by
  `0132_record_search_index.sql`) is one external-content FTS5 table for all collections. It is
  keyed by the integer `search_rowid` of `platform_record_search_index`, the mapping table that
  holds `project_id`, `database_id`, `collection_id`, `record_id`, `attribute`, the terms and an
  `indexed` flag, unique on the tenant tuple. Triggers on `platform_data_records` look the
  mapping up through the unique index and delete/insert one FTS row per attribute; adding or
  deleting a fulltext index is handled by a resumable schema job queued by `0132` instead of a
  whole-collection rebuild inside a trigger.

**Key triggers:** `platform_database_sequence_on_insert`/`_on_import_update`,
`platform_collection_sequence_on_insert`/`_on_import_update`,
`platform_schema_revision_insert`/`_update`/`_delete`,
`platform_record_sequence_on_insert`/`_on_import_update`,
`platform_record_search_insert`/`_update`/`_delete`.

**Lifecycle/cascade:** database → collections → schema/records/import parts/schema jobs is a
cascade chain. Collection deletion also has explicit cleanup in `src/catalog_writes.rs` for
`platform_record_relations` and `platform_list_cache`. Record deletion removes its relation
edges and search rows through explicit statements/triggers. `platform_record_sequences` keeps
its high-water mark after record deletion, so `$sequence` is not reused for new records.

**Gaps:** `platform_record_relations` and `platform_record_import_parts` have no direct
retention. The relations table is not covered by the project-delete cascade because it has no
FK; `catalog_writes` cleans it for database/collection deletes, but a direct project delete can
leave rows behind. `platform_record_import_parts` has no age column.

### 3.4 Transactions and mutation journals

**Tables (16):** `platform_transactions`, `platform_transaction_operations`,
`platform_transaction_baselines`, `platform_transaction_views`, `platform_transaction_patches`,
`platform_transaction_upsert_inputs`, `platform_transaction_upsert_resolved_inputs`,
`platform_transaction_upsert_specs`, `platform_transaction_numeric_specs`,
`platform_transaction_operator_fences`, `platform_transaction_relations`,
`platform_transaction_nested_specs`, `platform_record_batch`,
`platform_record_operator_runs`, `platform_record_operator_rows`,
`platform_record_delete_plan`.

- `platform_transactions` uses `PRIMARY KEY (project_id, id)`, a status check
  (`pending`, `committing`, `committed`, `rolled_back`, `failed`), an operation count, an
  `expires_at_ms`, `owner_id`, `database_type`, `finalization_token`, `failure`,
  `operation_batch_token` and a project FK. The owner/type index supports listing.
- `platform_transaction_operations` uses `PRIMARY KEY (project_id, transaction_id, position)`
  and cascades from the transaction. It stores the token, database/collection/record ids, the
  schema revision, action, JSON payload, validation error, numeric error, `deleted_sequence`,
  upsert/bulk flags, `operation_index`, `resolution` (0 journal, 1 pending view, 2 commit
  selection), `queued_at_ms`, `replaces_position`, `preview_patch`, `operator_patch` and
  `event_fields`. The record index and the
  `(project_id, transaction_id, coalesce(operation_index,position), position)` index cover
  commit replay and query selection.
- Every child journal (`baselines`, `views`, `patches`, `upsert_inputs`,
  `upsert_resolved_inputs`, `upsert_specs`, `numeric_specs`, `relations`, `nested_specs`) uses
  `(project_id, transaction_id, position[, ordinal])` and cascades from the operation.
  `platform_transaction_operator_fences` references the transaction, not an operation, and is
  marked `changed=1` by triggers on `platform_data_records`, `platform_collection_catalog` and
  `platform_database_catalog` when a collection read by the operator changes.
- `platform_record_batch` is a scratch table for one create/bulk request (renamed from
  `platform_record_create_batch` in `0077`); it has no FK and rows are deleted by the request
  path. `platform_record_delete_plan` is a scratch closure for cascade deletes; it also has no
  FK and rows are removed by the immediate batch, commit batch or rollback.
- `platform_record_operator_runs` has a TTL (`expires_at_ms`) and is pruned by
  `workers::records::prune_filtered_operators`; `platform_record_operator_rows` cascades from
  the run.

**Key triggers:** `platform_transaction_operator_record_insert`/`_update`/`_delete`,
`platform_transaction_operator_collection_insert`/`_update`/`_delete`,
`platform_transaction_operator_database_insert`/`_update`/`_delete`. These only set
`changed=1` on operator fences; they do not write the event outbox.

**Lifecycle/cascade:** deleting a transaction cascades its journal and every child. A successful
commit deletes the committed operations and temporary entries inside the same D1 batch.
`workers/database.rs` deletes transactions whose `expires_at_ms` is older than a 60-second grace;
a failed commit leaves the transaction `failed` until that sweep.

**Gaps:** the scratch tables have no age column and no scheduled sweep; they are expected to be
empty after each request/commit/rollback, so a crash between statements can leave rows that only
a manual check or the next transaction cleanup path removes.

### 3.5 Outbox, realtime ACL and presences

**Tables (5):** `platform_outbox`, `platform_event_log`, `platform_realtime_acl`,
`platform_presences`, `platform_presence_holds`.

**No views.** FTS5 is covered by other domains.

- `platform_outbox` is both the event queue and the audit journal. `id INTEGER PRIMARY KEY`
  (rowid alias), `project_id`, `actor_id`, `event`, `audit_event`, `audit_resource`, JSON
  `payload`, `created_at`, nullable `dispatched_at`, `transaction_token`,
  `transaction_position` (added by `0081`) and `realtime_only` (added by `0097`). There is no
  project FK. The partial index `platform_outbox_pending` covers pending rows; the
  `(project_id, id)` index is the realtime resume cursor; the transaction index supports commit
  settlement.
- `platform_event_log` is `outbox_id INTEGER PRIMARY KEY REFERENCES platform_outbox(id)` plus
  `received_at`. It records that the queue consumer observed the event.
- `platform_realtime_acl` is one row per outbox event (`outbox_id` PK, cascade), with a
  `parent_acl` JSON array, `child_security` flag, `resource_version` and `hidden_fields` JSON.
  Triggers on `platform_outbox` capture the audience, security flag and hidden-field list at
  event-write time, before a later permission change can rewrite history. Only record, file and
  presence events get an ACL row.
- `platform_presences` uses `sequence INTEGER PRIMARY KEY AUTOINCREMENT`, with unique
  `(project_id,id)` and `(project_id,user_id)`, an expiry, a generation and a JSON response.
  `platform_presence_holds` is keyed by `(project_id,socket_id)` and cascades from the presence;
  releasing the last hold deletes the presence through a trigger. User disable deletes
  presences; presence deletion emits an outbox event.

**Key triggers:** `platform_realtime_record_acl`, `platform_realtime_file_acl`,
`platform_realtime_presence_acl`, `platform_presence_release`, `platform_presence_deleted`,
`platform_presence_blocked_user`, `platform_function_event_origin_inserted`,
`platform_function_event_origin_settled`.

**Lifecycle/cascade:** `platform_outbox` has no FK, so it survives project deletion as a blanked
row (`0057`). `platform_realtime_acl` and `platform_webhook_deliveries` cascade from the outbox.
`platform_function_event_payloads` references the outbox with `ON DELETE RESTRICT`, which is why
outbox retention skips events whose payload is still waiting for a function job.

### 3.6 Storage

**Tables (6):** `platform_storage_buckets`, `platform_storage_files`, `platform_storage_gc`,
`platform_storage_parts`, `platform_storage_upload_gc`, `platform_file_tokens`.

- `platform_storage_buckets` uses `PRIMARY KEY (project_id,id)`, a `generation TEXT UNIQUE`, a
  `policy_revision`, a JSON `response` and `source_sequence`. The unique
  `(project_id,id,generation)` key lets a recreated bucket be distinguished from the old one.
- `platform_storage_files` uses `PRIMARY KEY (project_id,bucket_id,id)` and a globally unique
  `object_key`. It holds `state IN ('uploading','ready')`, `reserved_until_ms`, `revision`,
  `actor_id`, JSON `response`, multipart fields (`multipart`, `upload_owner`, `upload_mime`,
  `upload_id`, `lock_token`, `lock_until_ms`), `source_sequence` and `preview_name`. The
  composite FK to the bucket includes `bucket_generation` and cascades.
- `platform_storage_parts` is keyed by `(object_key,number)` and cascades from the file;
  `platform_storage_gc` and `platform_storage_upload_gc` are global R2 cleanup ledgers, not
  tenant-keyed.
- `platform_file_tokens` uses `PRIMARY KEY (project_id,id)`, a nullable `object_key` with
  `ON DELETE SET NULL ON UPDATE SET NULL`, a `resource_internal_id`, issue/expiry/access
  timestamps, a `legacy` flag and a JSON response. A partial unique index on `id` covers legacy
  rows; `(object_key)` supports file-token lookup.
- Triggers: `platform_storage_file_ready` adds `sizeActual` to the bucket's denormalized
  `totalSize` and emits `file.create`; `platform_storage_file_updated` emits `file.update`;
  `platform_storage_file_cleanup` queues the object in `platform_storage_gc` (with a five-minute
  grace for an interrupted upload) and subtracts the size; bucket create/update emit audit
  events; deleting an uploading multipart file queues the upload in `platform_storage_upload_gc`.

**Key triggers:** `platform_storage_bucket_created`, `platform_storage_bucket_updated`,
`platform_storage_file_ready`, `platform_storage_file_updated`,
`platform_storage_file_cleanup`, `platform_storage_upload_cleanup`,
`platform_file_token_created`, `platform_file_token_updated`, `platform_file_token_deleted`.

**Lifecycle/cascade:** deleting a bucket cascades files and parts; file deletion queues R2
objects for `storage::collect_garbage`, which also removes expired `uploading` rows and aborts
multipart uploads. Ready file rows are deleted only by the API or a user-initiated delete.

**Gaps:** `platform_storage_gc`/`platform_storage_upload_gc` have no FK and are global; a
project delete can leave rows until the GC sweep. Ready file bytes are not automatically
retained/expired; only migration exports have a retention sweep
(`workers/deletes.rs::exports`).

### 3.7 Messaging and MQTT

**Tables (17):** `platform_messaging_topics`, `platform_messaging_subscribers`,
`platform_messaging_sequences`, `platform_messaging_provider_catalog`,
`platform_messaging_provider_sequences`, `platform_messaging_messages`,
`platform_messaging_message_sequences`, `platform_messaging_delivery_plans`,
`platform_messaging_delivery_recipients`, `platform_messaging_delivery_mqtt_users`,
`platform_messaging_push_ledger`, `platform_messaging_mqtt_publications`,
`platform_messaging_target_sessions`, `platform_messaging_target_sequences`,
`platform_mqtt_connections`, `platform_mqtt_rates`, `platform_mqtt_cursors`.

**Views (3):** `platform_messaging_topic_models`, `platform_messaging_targets`,
`platform_messaging_subscriber_models`. **FTS5 (4):** `platform_messaging_topic_search`,
`platform_messaging_subscriber_search`, `platform_messaging_provider_search`,
`platform_messaging_message_search`.

- `platform_messaging_topics` uses `PRIMARY KEY (project_id,id)` with
  `UNIQUE (project_id,sequence)`, a JSON `subscribe` array, `qos`/`expiry` checks and a
  `delivery_sequence` high-water mark. Subscribers use `PRIMARY KEY (project_id,id)` with
  `UNIQUE (project_id,topic_id,target_id)` and `UNIQUE (project_id,sequence)`, cascading from
  topic and user. `platform_messaging_sequences` allocates topic/subscriber sequence numbers.
- `platform_messaging_provider_catalog` uses `PRIMARY KEY (project_id,id)`, unique sequence,
  provider/channel checks, a JSON options object and sealed credentials; the APNS partial index
  covers `(project_id,apns_bundle,sandbox,sequence)` for enabled push providers.
- `platform_messaging_messages` uses `PRIMARY KEY (project_id,id)` and
  `UNIQUE (project_id,sequence)`; `data`, `topics`, `users`, `targets` and `delivery_errors` are
  JSON, `status` is checked (`draft`, `scheduled`, `processing`, `sent`, `failed`), and
  `search_terms` is a generated column used by the FTS trigger. The dispatch index covers due
  scheduled messages.
- `platform_messaging_delivery_plans` uses
  `PRIMARY KEY (project_id,message_id,message_sequence)`, cascades from the message and has a
  phase machine
  (`topics`, `users`, `targets`, `emails`, `targetless`, `classify`, `wakes`, `ready`, `failed`).
  Recipients use `PRIMARY KEY (project_id,message_id,message_sequence,delivery_key)` and cascade
  from the plan; `delivery_mqtt_users` is the deduplicated MQTT user/topic set.
- `platform_messaging_push_ledger` uses `PRIMARY KEY (project_id,id)`, unique
  `(project_id,topic_sequence,delivery_sequence)` and unique
  `(project_id,topic_sequence,message_id)`; deleting a topic deletes its ledger rows.
  `platform_messaging_mqtt_publications` is an autoincrement stream keyed by message/delivery and
  cascades from the ledger.
- `platform_messaging_target_sessions` binds a target to the session that can receive its push;
  `platform_messaging_target_sequences` keeps project-wide target order derived from
  `platform_users.account_profile.targets` by triggers. Deleting a session removes its target
  bindings and rewrites `$.targets` through the trigger in `0067`.
- MQTT: `platform_mqtt_connections` is keyed by globally unique connection `id` with a user FK
  and expiry; `platform_mqtt_rates` is keyed by `(project_id,user_id,action,minute)`;
  `platform_mqtt_cursors` is keyed by `(project_id,user_id,client_id,topic)` with a
  `touched_at_ms` retention index.

**Key triggers:** `platform_messaging_topics_insert`/`_update`/`_delete`,
`platform_messaging_subscribers_insert`/`_update`/`_delete`,
`platform_messaging_subscribers_remove_deleted_targets`,
`platform_messaging_target_sessions_cleanup`, `platform_messaging_targets_on_session_delete`,
`platform_messaging_target_sequences_insert`/`_update`,
`platform_messaging_provider_insert`/`_update`/`_delete`,
`platform_messaging_messages_insert`/`_search`/`_sequence`/`_delete`,
`platform_messaging_push_tail`, `platform_messaging_push_tail_import`,
`platform_messaging_push_topic_deleted`.

**Lifecycle/cascade:** topics are project-scoped, so deleting a user does not delete its topics;
user deletion cascades subscribers, target sessions, MQTT state and presences. Topic deletion
cascades subscribers and push-ledger rows. Message deletion cascades delivery plans/recipients.
The 7-day push-ledger sweep and MQTT sweeps are in `events.rs`.

**Gaps:** messages, topics, subscribers and providers have no retention; deleting a message or
topic is an explicit API action. Target sequences are derived data and are rebuilt from
`account_profile` on updates, so direct JSON writes that bypass the triggers can drift.

### 3.8 Compute, deployments, functions and sites

**Tables (22):** `platform_compute_resources`, `platform_compute_deployments`,
`platform_compute_sequences`, `platform_compute_deployment_sequences`,
`platform_compute_variables`, `platform_compute_uploads`, `platform_compute_upload_parts`,
`platform_compute_build_intents`, `platform_compute_worker_bundles`,
`platform_compute_build_objects`, `platform_compute_archives`,
`platform_compute_archive_parts`, `platform_function_executions`, `platform_function_jobs`,
`platform_function_input_gc`, `platform_function_schedules`,
`platform_function_event_origins`, `platform_function_event_payloads`,
`platform_site_asset_sets`, `platform_site_assets`, `platform_site_publications`,
`platform_site_logs`.

**Views (3):** `platform_compute_search_terms`, `platform_compute_variable_views`,
`platform_function_schedule_config`. **FTS5 (1):** `platform_compute_search`.

- `platform_compute_resources` uses `PRIMARY KEY (project_id,kind,id)`, with
  `UNIQUE (project_id,kind,id,source_sequence)`, an `active_deployment_id`, a random `revision`,
  `enabled`, `request_timeout_seconds`, `execute_roles` JSON and a JSON `document`. The
  `platform_compute_sequences` table preserves the last function/site sequence after deletion;
  `platform_compute_remember_generation` records it before deleting a numeric sequence.
- `platform_compute_deployments` uses `PRIMARY KEY (project_id,id)` and a composite FK to the
  resource including `resource_sequence`, cascading with the resource. It stores
  `source_sequence`, `created_at_ms`, branch/installation, status, `adapter`, `fallback_file`,
  JSON `document`, `build_started_at_ms`, `build_ended_at_ms` and `runtime_metadata`. The
  branch index is partial on ready, installation-linked deployments. Resource/deployment
  triggers bump `revision`; `platform_compute_deployment_detach` removes deployment-triggered
  proxy rules, recomputes latest-deployment fields and clears the active pointer on delete.
- `platform_compute_variables` uses an autoincrement `sequence`, unique `(project_id,id)` and
  unique `(project_id,resource_kind,resource_id,resource_sequence,key)`; `resource_kind` may be
  `function`, `site` or `project`. Secret values are stored as a sealed JSON object; non-secret
  values are plaintext. `platform_compute_variable_views` rebuilds the public model. The table
  was rebuilt in `0049_project_variables.sql`; the old table was dropped and the new one renamed.
- Uploads: `platform_compute_uploads` is keyed by `(project_id,deployment_id)` with part count,
  received count, options and timestamps; `platform_compute_upload_parts` is keyed by
  `(project_id,deployment_id,number)` with a unique `object_key`; parts cascade from the upload.
  `platform_compute_build_intents` has lease/attempts and is deleted on build completion or
  cancellation. `platform_compute_worker_bundles` is keyed by `(project_id,deployment_id)` with
  a byte-size check and guard triggers; `platform_compute_build_objects` tracks R2 BUILD/SITES
  objects for `compute_builds::objects::collect_garbage`. Archives and archive parts follow the
  same pattern; deleting a part queues its object in `platform_storage_gc`.
- `platform_function_executions` uses `sequence INTEGER PRIMARY KEY`, unique `(project_id,id)`
  and a composite FK to the function resource; it stores the JSON response, `created_at_ms`,
  `source_order`, `event_outbox_id` (SET NULL) and `recurring_due_at_ms`. `platform_function_jobs`
  is keyed by `(project_id,execution_id)` and cascades from the execution; its pending/running
  partial indexes drive dispatch. `platform_function_input_gc` tracks staged input expiry and is
  deleted by the job consumer, not by a sweep.
- `platform_function_schedules` is keyed by `(project_id,function_id,function_sequence)` and
  cascades from the resource; `platform_function_schedule_config` derives schedule/interval from
  the resource document, and triggers add/update/delete schedule rows. This is a **second
  schedule representation** alongside `platform_schedules` (`0111`), with no FK between them.
- `platform_function_event_origins` is one row per outbox event that should trigger functions
  (deleted when the outbox row dispatches); `platform_function_event_payloads` holds the
  projected function event body and is referenced by jobs and by the outbox with RESTRICT.
- Static sites: `platform_site_asset_sets` is keyed by
  `(project_id,deployment_id,digest)`; `platform_site_assets` by
  `(project_id,deployment_id,asset_set,path)`; `platform_site_publications` by
  `(project_id,deployment_id)`. The publication guard trigger verifies the asset set is complete
  and belongs to a static site deployment. `platform_site_logs` uses `sequence` PK, unique
  `(project_id,id)`, a composite FK to the site resource and date/site indexes.

**Key triggers:** `platform_compute_resource_revised`,
`platform_compute_deployment_inserted`/`_revised`/`_deleted`,
`platform_compute_deployment_detach`, `platform_compute_remember_generation`,
`platform_compute_remember_deployment_sequence`, `platform_compute_remove_domain_rules`,
`platform_compute_upload_part_received`/`_removed`, `platform_compute_build_drop_canceled`,
`platform_compute_worker_bundle_matches_deployment`,
`platform_compute_worker_bundle_preserves_identity`,
`platform_compute_archive_part_removed`, `platform_compute_search_*`,
`platform_function_schedule_added`/`_changed`, `platform_function_jobs_has_input`,
`platform_function_jobs_collect_input`, `platform_site_publication_is_complete`.

**Lifecycle/cascade:** deleting a function/site cascades deployments, variables, schedules,
executions/jobs, site assets/publications, logs and worker bundles. Deleting a deployment
cascades uploads, build intents, archives/parts, asset sets/assets and worker bundles; it also
detaches proxy rules and clears the active pointer. Deleting a build/site object row queues the
R2 object for GC.

**Gaps:** `platform_compute_build_objects`, `platform_function_input_gc` and the sequence
counters have no project FK; a direct project delete can leave them until GC/consumer activity.
`platform_compute_resources`/`deployments` have no retention: ready artifacts stay until an API
delete.

### 3.9 Console, notifications, usage, alerts and scheduled-task ledger

**Tables (8):** `platform_notifications`, `platform_usage_events`, `platform_usage_gauges`,
`platform_monitors`, `platform_monitor_alerts`, `platform_monitor_sequences`,
`platform_monitor_usage_metrics`, `platform_worker_jobs`.

**Views (2):** `platform_monitor_search_terms`, `platform_monitor_alert_search_terms`.
**FTS5 (2):** `platform_monitor_search`, `platform_monitor_alert_search`.

- `platform_notifications` uses a global `sequence` PK, a `project_id` FK (the console project
  owns the row), a `target_project_id` subject, resource/team targeting columns, `read`,
  permissions JSON and message metadata. `UNIQUE (project_id,id)` makes ids project-local; the
  partial unique `(project_id,message_id,channel,recipient_hash)` deduplicates the notification
  center. The code in this tree reads and marks notifications read; no Worker insert/delete path
  was found for the table, so rows are currently an imported/read-only projection.
- `platform_usage_events` and `platform_usage_gauges` both use a global `sequence` PK, a project
  FK, `metric`, `time_ms`, `value` and a JSON `dimensions` object, with series/window indexes.
  The `stats.resources` sweep writes 14 gauges per project (bounded 50 projects per run,
  resumable through `platform_worker_jobs.cursor`) and only when the newest value differs.
  `platform_usage_events` is read by the usage routes but has no writer in this Worker; the
  expected writer is the missing `worker-stats-usage` pipeline.
- `platform_monitors` (43 columns) and `platform_monitor_alerts` use project-scoped ids with
  unique `$sequence`; `platform_monitor_sequences` allocates monitor/alert sequence numbers.
  `platform_monitor_usage_metrics` uses
  `PRIMARY KEY (project_id,metric,resource_type,resource_id,time_ms)`. Monitor/alert routes write
  monitors and update alerts; no Worker writer was found for `platform_monitor_usage_metrics`,
  so read series are empty unless imported. Both monitor tables have FTS triggers.
- `platform_worker_jobs` is global, keyed by task `name`, with last start/finish/success, run and
  failure counts, `observed`, a resumable `cursor` and `last_error`. It is the interval gate and
  outcome ledger for the `workers::*` Cron matrix and is **never pruned** (`0119_worker_jobs.sql`
  says so explicitly).

**Key triggers:** `platform_monitors_allocate_sequence`,
`platform_monitor_alerts_allocate_sequence`, `platform_monitor_search_insert`/`_update`/
`_delete`, `platform_monitor_alert_search_insert`/`_update`/`_delete`. The console project
catalog triggers are listed in [Projects and tenancy](#31-projects-and-tenancy).

**Lifecycle/cascade:** project deletion cascades notifications, usage and monitors. The special
`console` project is seeded by `0001` and cannot be deleted by the project API. Deleting a
monitor does not delete its resolved alerts; the shared `platform_monitor_sequences` high-water
mark keeps sequence numbers monotonic.

### 3.10 Service modules

**Tables (27):** `platform_webhooks`, `platform_webhook_deliveries`, the eight video tables
(`platform_videos`, `platform_video_sequences`, `platform_video_profiles`,
`platform_video_renditions`, `platform_video_rendition_segments`, `platform_video_captions`,
`platform_video_caption_segments`, `platform_video_timelines`), `platform_migrations`, the ten
review/report tables (`platform_review_installations`, `platform_review_sequences`,
`platform_review_repositories`, `platform_review_reviews`, `platform_review_findings`,
`platform_review_learnings`, `platform_review_events`, `platform_review_usage`,
`platform_reports`, `platform_insights`), and the six VCS tables
(`platform_vcs_installations`, `platform_vcs_repositories`, `platform_vcs_detections`,
`platform_vcs_pkce`, `platform_vcs_state_locks`, `platform_vcs_jobs`).

**Views (6):** `platform_review_repository_catalog`, `platform_review_catalog`,
`platform_review_event_catalog`, `platform_review_learning_catalog`, `platform_report_catalog`,
`platform_insight_catalog`. No FTS5 tables in this domain.

- **Avatars** (`0105_avatar_photos.sql`, counted under users): `platform_user_photos` and
  `platform_team_photos` are owner-keyed side tables; the bytes are in the `AVATARS`/`FILES`
  R2 buckets. The tables cascade with the owner, but the avatar routes (or a bucket lifecycle
  rule) own the R2 object; an Admin API delete can leave the object behind.
- **Webhooks** (`0106_webhooks.sql`): `platform_webhooks` is project-FKed with a per-project
  sequence, name/description/URL length checks, an `events` JSON array, an enabled flag, TLS,
  HTTP basic-auth fields, a sealed secret and a log. `platform_webhook_deliveries` is keyed by
  an integer `id` PK with `UNIQUE (outbox_id,webhook_id)`, an outbox FK cascade, a webhook FK
  cascade and a status/attempt/next-attempt ledger. `platform_webhook_delivery_fanout` inserts
  one candidate row per enabled webhook when an outbox row is inserted, excluding
  `realtime_only` and console events. The delivery pass prunes terminal rows after seven days,
  but it is only called from an authenticated `/v1/webhooks` request today; the scheduler hook
  is documented as a pending one-line call in `src/webhooks/delivery.rs`.
- **Videos** (`0107_videos.sql`, plus `platform_video_profiles` from `0111`): eight tables for
  video, sequence, profile, rendition, rendition segment, caption, caption segment and timeline.
  Every table is project-FKed; renditions/segments/timelines/captions cascade from the video.
  Most rows keep the reference model in `response`; `platform_video_profiles` is the exception
  (flat name/codec/bit-rate/size columns). Flat columns back filters/cursors for the other
  tables. Artifact bytes live in the `FILES` R2 bucket under `videos/{projectId}/...`.
  Video/rendition/caption triggers emit audit/realtime outbox events. No retention sweep.
- **Migrations API** (`0108_migrations.sql`): `platform_migrations` is project-FKed, keyed by
  `(project_id,id)` with a per-project sequence, status/stage/source, optional
  destination/resource columns and a JSON response. It stores no credentials. Indexes cover
  created, status, stage, source, resource and parent resource. Rows are deleted by the API;
  there is no retention.
- **Reviews and Advisor** (`0109_reviews.sql`): installations, a sequence table, repositories,
  reviews, findings, learnings, events, usage, reports and insights. All are project-FKed with
  unique `$sequence`; reviews outlive repository rows (turning code review off keeps queued
  reviews), findings/events cascade from the review, insights cascade from the report. The
  repository/review/event/learning/report/insight catalog views rebuild the public models.
  `platform_review_installations` overlaps the VCS installation table added later; the
  migration comment says VCS should adopt or replace it. No retention sweep.
- **VCS** (`0112_vcs.sql`): installations keyed by `(project_id,id)` with unique
  provider/installation, repositories, detections, PKCE verifiers, one-time state/receipt locks
  and durable job rows. Installations cascade from the project; repositories/detections cascade
  from the installation. `platform_vcs_pkce` is keyed by `(project_id,nonce,provider)` and its
  verifier is deleted when the callback redeems it; an abandoned authorization leaves a row.
  `platform_vcs_jobs` is documented as durable work for a later consumer, but no consumer or
  prune exists in this tree; `platform_vcs_state_locks` is also never deleted.
- **Project platform** (`0111_project_platform.sql`): `platform_project_transfers` and
  `platform_schedules`. Transfers store a secret and expiry; schedules are a generic soft
  reference to a function/execution/message, with `active`, `interval_minutes`, `data` JSON and
  region. Neither has a TTL sweep; transfers are deleted by their routes on completion/cancel.

**Key triggers:** `platform_webhook_delivery_fanout`; the eight video outbox triggers
(`platform_videos_created`/`_updated`/`_deleted`,
`platform_video_renditions_created`/`_deleted`,
`platform_video_captions_created`/`_updated`/`_deleted`); and the per-collection review/report
sequence triggers (`platform_review_*_insert`, `platform_review_*_sequence`,
`platform_reports_insert`, `platform_reports_sequence`, `platform_insights_insert`,
`platform_insights_sequence`). VCS has no triggers.

**Lifecycle/cascade:** the project FK cascades webhooks, videos, migrations jobs, reviews,
reports/insights and VCS state. Deleting a webhook deletes its deliveries; deleting a video
cascades renditions/segments/captions/timelines; deleting a review cascades findings/events;
deleting a report cascades insights. VCS installations cascade repositories/detections; VCS
jobs are project-FKed but have no delete path in this tree.

## 4. Outbox, cache, usage and audit persistence

### 4.1 Outbox and audit

There is no dedicated audit table. `platform_outbox` is the audit journal as well as the event
queue:

| Column | Meaning |
|---|---|
| `event` | Realtime/function/webhook event name, e.g. `databases.<db>.collections.<col>.documents.<id>.create` |
| `audit_event` | Audit action, e.g. `document.create`, `file.update`, `user.update` |
| `audit_resource` | Audit resource, e.g. `database/<db>/collection/<col>`, `file/<id>`, `user/<id>` |
| `payload` | Public model/event body |
| `created_at` | Event timestamp used by realtime replay |
| `dispatched_at` | Set only after the queue consumer has run functions/realtime and written `platform_event_log` |

The audit trail therefore has the outbox retention window: seven days by default
(`_APP_MAINTENANCE_RETENTION_EVENTS`), and only for dispatched rows. Deleting a project blanks
its outbox rows (`0057_console_project_catalog.sql`) instead of preserving them. If audit
retention must exceed the realtime resume window, an external audit sink is required.

Outbox writes happen in the same D1 transaction as the mutation:

- Row writes compose `[guard, write, outbox, nested/relation statements]` and call
  `db.batch(...)`; the outbox insert is a guarded
  `INSERT ... SELECT ... WHERE EXISTS (mutation_token)` so an event cannot be published for a
  row the batch did not write (`src/records/writes.rs`, around lines 811–835).
- Catalog/schema, storage, compute, messaging and service modules either add an explicit outbox
  statement to the same batch or rely on table triggers. Storage and video events are mostly
  trigger-generated; record/catalog/compute writes mostly use explicit guarded inserts.
- The scheduler publishes at most 100 pending outbox rows per tick to the `EVENTS` queue
  (`src/events.rs`). The consumer runs function scheduling and realtime pulse, then writes
  `platform_event_log` and sets `dispatched_at` in one two-statement batch. A retry is safe
  because the log insert is `ON CONFLICT DO NOTHING`, and the update only touches
  `dispatched_at IS NULL`.
- `maintenance.outbox` deletes only dispatched rows older than the retention window and skips
  any row with a `platform_function_event_payloads` reference (`ON DELETE RESTRICT`). It deletes
  the log row first, then the outbox row, in one batch.
- Webhook deliveries are fanned out by a trigger in the outbox-insert transaction. The actual
  HTTP send is asynchronous and updates the ledger separately; a failed attempt remains
  `failed`/`pending` with a future `next_attempt_at_ms`.

### 4.2 Cache

`platform_list_cache` is the only response cache in D1. It is not invalidated by record writes;
a list can serve stale documents/totals until `expires_at_ms`. The key covers schema revision
and collection permissions, so schema/permission changes naturally miss old entries, and
catalog writes explicitly delete affected rows. Cache storage is best-effort: a row exceeding
the D1 2 MB row/string limit fails the insert and is treated as a miss
(`src/records/cache.rs`).

`platform_oidc_jwks` is a global JWKS cache keyed by issuer URL, with `refresh_after_ms` and a
lease; it is not tenant-scoped.

The 13 FTS5 tables are indexes, not caches, but they are derived data with the same operational
property: a restore that omits shadow tables leaves them stale. The `*_search_terms` views are
the rebuild source for users/teams/monitors/projects/compute.

### 4.3 Usage

| Table | Writer | Read by | Retention |
|---|---|---|---|
| `platform_usage_events` | no Worker writer found (expected usage pipeline) | `/v1/usage` | 180 days, `maintenance.usage_events` |
| `platform_usage_gauges` | `workers/stats.rs` (`stats.resources`) | `/v1/usage` | none, kept by design |
| `platform_monitor_usage_metrics` | no Worker writer found | alerts/monitor routes | none |
| `platform_site_logs` | site request path | usage/network metrics | 14 days default (`_APP_MAINTENANCE_RETENTION_EXECUTION`) |
| `platform_function_executions` | function dispatch | usage/execution metrics | 14 days default, skips rows with jobs |

`stats.resources` counts users, teams, sessions, databases, collections, documents, buckets,
files, storage bytes, functions, sites, deployments, messages and topics from the existing
tables. It writes a gauge only when the newest value for that project/metric differs, in a batch
per project, and advances its cursor after the page. This is eventual, not transactional with
the source mutations.

### 4.4 How the Worker writes transactionally

D1 `batch()` is the atomicity primitive used throughout the Worker; the Worker does not issue
explicit `BEGIN`/`COMMIT` from application code.

- A normal record write is one batch containing the schema/authorization guard, the row
  upsert/delete, the guarded outbox insert, and any nested/relation statements. Either all
  statements commit or none do.
- A transaction commit (`src/transactions/effects.rs`) is one large batch: revalidation/status
  transition, replay of every journaled operation, relation/nested publication, deletion of
  committed operations and temporary entries, event publication, and historical realtime ACL
  snapshots. The status update is guarded by `status='pending'`, the unexpired TTL and the
  operation count, so a concurrent or stale commit cannot finalize twice.
- A failed batch leaves the transaction/journal in its prior state; a later retry can re-run
  the commit. The finalization token prevents two commits from both transitioning the row.
- Storage/compute/messaging writes use the same `db.batch` pattern; R2 deletes are never in the
  D1 batch. The row/GC queue is committed first and the object deletion is retried by the
  scheduler (`platform_storage_gc`, `platform_storage_upload_gc`,
  `platform_compute_build_objects`).
- `platform_worker_jobs` is written after each task, not in the same transaction as the task’s
  work. A crash between the work and the ledger write repeats the task on the next tick; every
  sweep is idempotent (bounded `DELETE`, `NOT EXISTS` guards, cursor repeats).

## 5. Migration ordering, replay, STRICT tables and triggers

### 5.1 Ordering and replay

- Wrangler applies files in `migrations_dir = "migrations"` in filename order and records each
  applied filename in its internal `d1_migrations` table (`crates/fullboard/worker/wrangler.toml`).
  The Worker never applies migrations at runtime; a missing table is a runtime error (except
  `platform_worker_jobs`, which `workers::load` tolerates until `0119` is applied).
- There are 123 files and fifteen authoring gaps: **0102, 0113, 0115, 0116, 0117 and
  0120–0129**. Git history shows no deleted migration file, so these are numbering gaps, not
  removed history.
  Never renumber or rename an applied file: Wrangler tracks names, so a rename looks like a new
  migration and re-runs it.
- The sequence is not idempotent as a whole. Most files use plain
  `CREATE TABLE`/`CREATE INDEX`/`CREATE TRIGGER`; a replay on a partially migrated database
  fails. The transform migrations are the most sensitive: `0026_email_login_tokens.sql`,
  `0027_account_tokens.sql` and `0029_external_identities.sql` rename/create/copy/drop;
  `0049_project_variables.sql` rebuilds the compute-variable table under a temporary name;
  `0077_record_mutation_batches.sql` renames the record batch. All require the exact prior
  schema and data.
- Trigger changes are applied by `DROP TRIGGER` + `CREATE TRIGGER` in later migrations
  (`0026`, `0028`, `0030`, `0046`, `0051`, `0074`, `0076`, `0097`, `0100`, `0101`). The final
  trigger set is order-dependent.
- Backfills are single statements: `0103_record_query_operators.sql` backfills
  `platform_record_search` for every existing record and `0101_target_sequences.sql` allocates
  target sequences. On a large database, these can approach D1's 30-second query limit; a
  production migration should run them in batches outside the migration file if the data volume
  warrants it.
- The local `.wrangler` D1 in this workspace had no `d1_migrations` table and zero `platform_*`
  tables at the time of this audit; local state is disposable and must not be used to infer
  production state. `docs/deployment.md` still describes 112 files, a 99-migration local state
  and gaps including `0103`; those numbers are stale relative to the current 123 files.

### 5.2 STRICT tables

All 151 logical tables are `STRICT`. `0093_record_relations.sql` created
`platform_record_relations` without the keyword; `0131_relation_integrity.sql` rebuilt it with
`STRICT` and five cascading foreign keys. `STRICT` gives SQLite type enforcement (no implicit
string/integer coercion) and is why booleans are explicit `INTEGER ... CHECK (col IN (0,1))`
columns, timestamps are `INTEGER` milliseconds or `TEXT`, and JSON is `TEXT` with
`json_valid`/`json_type` checks.

The model mixes timestamp encodings:

- milliseconds: `created_at_ms`, `expires_at_ms`, `time_ms`, `next_attempt_at_ms`, etc.;
- ISO text: `created_at`, `updated_at`, `queued_at`, `dispatched_at` and the JSON model’s
  `$createdAt`/`$updatedAt`.

Queries that compare across tables must convert (`julianday`, `strftime`, `unixepoch`), and a
future schema should not assume one representation.

### 5.3 Triggers

160 triggers provide behavior that would otherwise be easy to omit from one write path:

- **audit/outbox emission** — storage, file tokens, presences, videos, webhooks, project/user
  registration and session creation;
- **sequence allocation** — users, teams, memberships, catalog, records, messaging, compute,
  reviews, monitors;
- **FTS synchronization** — users, teams, memberships, projects, proxy rules, records, compute,
  messaging, monitors;
- **revision/denormalized state** — schema revision, bucket `totalSize`, compute revision and
  latest-deployment fields, messaging delivery sequence;
- **realtime ACL snapshots** — records, files, presences;
- **fan-out/cleanup** — webhook deliveries, function event origins, session/device cleanup,
  presence holds, storage GC, upload cleanup, password/contact token invalidation;
- **guards** — proxy hostname reservation, static-site publication completeness, worker-bundle
  ownership/status, function input availability.

D1 counts rows changed by triggers in a statement’s `meta.changes` (`src/workers/mod.rs`
documents this), so a cleanup that also queues an R2 object reports both. Triggers are part of
the write transaction; a failure aborts the whole batch.

### 5.4 D1 limits that shaped the model

The relevant D1 limits are the current published ones (10 GB per database, 2 MB per row/string,
100 KB per SQL statement, 100 bound parameters, 100 columns per table, 5 compound-select terms,
30 s query, 50 MB result, 1000 queries per Worker invocation; `batch()` counts as one query and
is single-threaded per database). See
<https://developers.cloudflare.com/d1/platform/limits/>.

| Limit | Consequence in this schema |
|---|---|
| 10 GB per database, single primary | One database for every tenant; no sharding. Only `project_id` separates tenants. Capacity planning must include `platform_data_records`, `platform_outbox`, `platform_list_cache` and `platform_usage_events`. |
| 2 MB row/string | Large values are JSON text in `response`/`document` columns; blobs are in R2. `platform_list_cache` tolerates an oversized row as a cache miss. A record whose JSON response approaches 2 MB cannot be stored. |
| 100 KB SQL statement | `platform_record_import_parts` stages a record in fragments (`0009`); `platform_record_batch` stages batch rows (`0075`); `catalog_writes` returns `413 general_payload_too_large` when a schema value exceeds the limit. |
| 100 bound parameters | Complex writes are expressed as multiple statements in one batch rather than a single very wide parameter list; JSON payloads carry the variable-length parts. |
| 100 columns per table | The widest table is `platform_monitors` at 43 columns; there is room for additive migrations without a table rebuild. |
| 5 compound-select terms | The union views (`platform_team_role_grants`, `platform_login_proofs`, `platform_identity_emails`) stay at 2–3 terms. |
| 30 s query / 50 MB result | Cleanup sweeps are bounded (commonly 100–2,000 rows; some batches are 16–50); list routes cap page sizes; list-cache halves are separate rows so a large total does not force a large result. |
| Single-threaded database | No long-lived application transactions; multi-request transactions are journaled in D1 and committed with one bounded batch replay. Sweeps are idempotent and interval-gated by `platform_worker_jobs`. |
| `batch()` is atomic and counts as one query | The Worker uses batches for mutation + outbox + nested/relation statements, transaction commit, event acknowledgement and cleanup queues. |

## 6. Gaps, local-only assumptions and risks

### 6.1 Numbering and documentation drift

- 123 files, latest `0138_worker_schedules.sql`.
- Missing numbers: `0102`, `0113`, `0115`, `0116`, `0117` and `0120`–`0129` (fifteen).
- `docs/deployment.md` says 112 files, lists `0103` among the gaps and says the local database
  is 99 migrations behind. The current tree has 123 files and `0103` exists. The same document
  says there are no virtual tables; the current tree has 13 FTS5 tables. Treat `data-model.md`
  as the schema count reference and update the deployment snapshot separately.
- The local `.wrangler` D1 checked during this audit had no `d1_migrations` table and no
  `platform_*` tables. A local run must apply migrations before any route works.

### 6.2 Local-only assumptions

- `wrangler.toml` uses a placeholder D1 id (`00000000-0000-0000-0000-000000000000`) and a
  `-local` database name; production must replace both.
- The `console` project row is seeded by `0001_platform.sql`; the console project id is a
  reserved tenant.
- `platform_oidc_jwks` is a global cache keyed by URL, not by project; it assumes a shared
  issuer.
- The scheduler's certificate/proxy work makes no network call without an edge configuration;
  in the local/no-network profile it only marks local certificate state and clears leases.
  `workers/certificates.rs` documents this.
- Mail is sent inline through the `AUTH_EMAIL` binding with per-table retry state; there is no
  mail queue. `workers/mail.rs` only reports backlog.
- Webhook delivery is drained from an authenticated `/v1/webhooks` request, not from Cron; the
  scheduler hook is a documented pending one-line call in `src/webhooks/delivery.rs`.
- `platform_usage_events` and `platform_monitor_usage_metrics` have no Worker writer in this
  tree; monitor/usage routes read whatever was imported.
- `platform_vcs_jobs` has no consumer or prune in this tree; it is inserted by VCS code and left
  for a later worker.
- Realtime and MQTT sockets live in Durable Objects, not D1; D1 stores the ACL/presence and
  resume journal (`platform_outbox`) only.
- Screenshot capture is absent; deployment screenshot fields are preserved as imported and no
  screenshot job is invented (`src/workers/mod.rs`).

### 6.3 Schema risks

1. **One 10 GB database for all tenants.** Every project shares `platform_data_records`,
   `platform_outbox`, `platform_list_cache`, `platform_usage_events` and the FTS shadow tables.
   There is no sharding or per-tenant database. A hot tenant or an FTS/backfill can consume the
   whole database’s capacity.
2. **`platform_outbox` is the realtime resume journal.** `0130_outbox_autoincrement.sql`
   rebuilt it with `INTEGER PRIMARY KEY AUTOINCREMENT`, so an id is never reused after retention
   pruning (the earlier `max(rowid)+1` risk is gone). The remaining risk is retention itself: a
   client whose cursor is older than the seven-day window silently misses every event in
   between, and webhook/function ledgers key on the same `outbox_id`.
3. **`platform_record_relations` is a shared junction index.** `0131_relation_integrity.sql`
   rebuilt it as `STRICT` with five cascading foreign keys (project, both collection ends and
   both record ends), and `0134_relation_validation.sql` raises `relationship_value_invalid`
   when an end names a record that does not exist. A project delete now removes the edges; only
   a writer that disables the triggers and foreign keys can leave a dangling one.
4. **Seven tables carry `project_id` but no FK at all:** `platform_outbox`,
   `platform_jwt_session_owners`, `platform_proxy_hostnames`, `platform_function_input_gc`,
   `platform_compute_build_objects`, `platform_record_search_index`,
   `platform_record_delete_plan`. Some are intentional (outbox survives project deletion;
   hostname cleanup is remote), but `function_input_gc` and `compute_build_objects` can outlive
   a project delete until a GC/consumer runs. `record_search_index` is cleaned by the `0132`
   record delete trigger and `record_delete_plan` is request scratch.
5. **Audit is the outbox, and the outbox is pruned.** There is no separate audit table; audit
   rows expire after seven days by default, and project deletion blanks them. Any compliance
   requirement beyond the realtime window needs an external audit sink.
6. **JSON `response`/`document` is a second source of truth.** `platform_data_records`,
   `platform_database_catalog`, `platform_collection_catalog`, storage buckets, compute
   resources/deployments, videos, messaging and notifications all keep a public-model JSON blob
   beside flat columns and trigger-maintained denormalized values. Direct SQL, restore, or a
   trigger miss can make the two disagree (for example `platform_storage_buckets.response.totalSize`,
   compute latest-deployment fields, or `account_profile` e-mail/phone versus the flat columns).
7. **Duplicate models.** `platform_function_schedules` and `platform_schedules` both represent
   schedules with no FK/link; `platform_review_installations` and `platform_vcs_installations`
   both represent VCS installations (the `0109` comment says VCS should adopt or replace the
   review table); `platform_messaging_messages.schedule_id` is a soft link to
   `platform_schedules`. These can drift.
8. **FTS5 shadow-table size and rebuild cost.** 13 FTS tables add 64 shadow tables. They are
   trigger-maintained from JSON/schema definitions; a restore that omits virtual-table shadow
   data leaves search stale until the collection/user/project search terms are rebuilt. The
   shared `platform_record_search` is one table for all collections, unlike the reference’s
   per-collection indexes, so the query compiler must scope by project/database/collection/
   attribute to avoid cross-tenant leakage.
9. **Transform/backfill migrations are replay-sensitive.** `0026`, `0027`, `0029`, `0049`,
   `0077` copy/drop/rename tables; `0101` and `0103` backfill in one statement. A replay on a
   large or partially migrated database can fail or exceed the 30 s query limit; production
   should apply these in a controlled window and batch the backfills.
10. **Several service tables have no retention or consumer.** `platform_vcs_jobs`,
    `platform_vcs_pkce`, `platform_vcs_state_locks`, `platform_migrations`,
    `platform_project_transfers`, `platform_notifications`,
    `platform_monitors`/`platform_monitor_alerts`, `platform_videos`,
    `platform_review_*` and `platform_reports`/`platform_insights` grow until an explicit
    delete. `platform_worker_jobs` is intentionally never pruned (one row per task, so
    bounded).

## 7. Retention and cleanup matrix

### 7.1 Tables with a direct scheduled sweep

These tables have a bounded cleanup task. The intervals are the `platform_worker_jobs` gate or
the every-minute Cron path, not a schema constraint.

| Table(s) | Sweep | Retention |
|---|---|---|
| `platform_outbox`, `platform_event_log`, `platform_realtime_acl` | `maintenance.outbox` (10 min) | 7 days after dispatch (`_APP_MAINTENANCE_RETENTION_EVENTS`); skips function payload RESTRICT |
| `platform_session_refresh` | `maintenance.refresh_nonces` (10 min) | `expires_at_ms` |
| `platform_messaging_delivery_plans`, recipients, MQTT users | `maintenance.delivery_plans` (1 h) | 7 days after terminal message (`_APP_MAINTENANCE_RETENTION_DELIVERIES`) |
| `platform_usage_events` | `maintenance.usage_events` (1 h) | 180 days (`_APP_MAINTENANCE_RETENTION_USAGE`) |
| `platform_sessions` | `deletes.sessions` (10 min) + `project::prune_sessions` | `expires_at_ms` / project invalidation |
| `platform_file_tokens` | `deletes.file_tokens` (10 min) | `expires_at_ms` |
| `platform_compute_uploads`, `upload_parts` | `deletes.canceled_uploads` (1 h) + deployment sweep | canceled/failed/ready uploads with missing parts; deployment idle `_APP_STORAGE_UPLOAD_RETENTION` |
| `platform_transactions` + children | `database.transactions` (10 min) | TTL + 60 s grace |
| `platform_transactions` operation batches | `transactions::operations::prune_expired` (every tick) | `expires_at_ms` |
| `platform_presences`, `platform_presence_holds` | `presences::prune` (every tick) | expiry, plus orphaned realtime presences |
| `platform_list_cache` | `records::prune_list_cache` (every tick) | `expires_at_ms` |
| `platform_record_operator_runs`, `_rows` | `records::prune_filtered_operators` (every tick) | `expires_at_ms` |
| `platform_messaging_push_ledger`, `platform_messaging_mqtt_publications` | `dispatch::prune_push_ledger` (every tick) | 7 days |
| `platform_mqtt_connections`, `_rates`, `_cursors` | `mqtt::prune` (every tick) | expiry, 2 minutes, 7 days |
| `platform_auth_attempts`, `platform_auth_devices` | `account::prune_attempts`, `prune_devices` (every tick) | expiry |
| `platform_passkeys`, `_challenges`, `_tokens` | `account::prune_passkeys` (every tick) | unverified 5 min; challenge/token expiry |
| `platform_mfa_challenges` | `account::mfa::prune` (every tick) | expiry |
| `platform_account_tokens` | `email_tokens::maintain` (every tick) | expiry; stale `sending` becomes `uncertain` |
| `platform_oauth2_flows`, `platform_oauth2_login_proofs` | `oauth2::prune`, `prune_oauth2_proofs` (every tick) | expiry |
| `platform_project_keys` | `project::keys::prune` (every tick) | ephemeral keys only |
| `platform_site_logs`, `platform_function_executions` | `site_logs::prune`, `function_executions::prune` (every tick) | 14 days (`_APP_MAINTENANCE_RETENTION_EXECUTION`) |
| `platform_function_event_payloads` | `event_dispatch::prune` (every tick) | after outbox dispatch and no job |
| `platform_storage_files` (uploading), `platform_storage_gc`, `platform_storage_upload_gc` | `storage::collect_garbage` (every tick) | upload reservation expiry; R2 object grace |
| `platform_compute_build_objects` | `compute_builds::objects::collect_garbage` (every tick) | `cleanup_from_ms` |

### 7.2 Tables without a fixed retention policy

The following tables have no fixed-age/expiry retention. "Cleanup owner" is the only mechanism
that removes their rows; "None" means the table grows until an explicit API delete or a
project/user cascade, and some have no delete path at all. Tables with a bounded expiry sweep
are in [7.1](#71-tables-with-a-direct-scheduled-sweep).

| Table(s) | Cleanup owner / scheduled task | Notes |
|---|---|---|
| `platform_worker_jobs` | None | One row per scheduled task; explicitly never pruned (`0119`). |
| `platform_record_relations` | Project/collection/record cascade (`0131`) | `STRICT`; `0134` rejects a missing reference on insert. |
| `platform_function_input_gc` | Function job consumer | No FK; project delete leaves rows. |
| `platform_record_batch`, `platform_record_delete_plan` | Request/commit/rollback paths | Scratch tables; should be empty, no sweep. |
| `platform_project_transfers` | API delete on completion/cancel | Has `expires_at`; no TTL sweep. |
| `platform_proxy_hostnames` | `certificates.hostnames` + edge reconcile | No TTL; local orphan cleanup only when the hostname never reached an edge. |
| `platform_project_keys` (non-ephemeral) | API revoke | Only ephemeral keys are swept; long-lived project keys persist by design. |
| `platform_schedules` | None | Soft resource link; no retention. |
| `platform_migrations` | API delete only | Job ledger; no retention. |
| `platform_vcs_jobs` | None | Inserted but no consumer/prune in this tree. |
| `platform_vcs_pkce` | Redeemed by the OAuth callback | No TTL sweep; abandoned authorize starts remain. |
| `platform_vcs_state_locks` | None | One-time OAuth/receipt locks; never deleted. |
| `platform_webhooks` | API delete only | Credentials/logs stay until webhook deletion. |
| `platform_webhook_deliveries` | Authenticated webhook drain only | 7-day prune is not scheduled; pending rows can accumulate. |
| `platform_notifications` | None found | Read/update path only; no Worker insert/delete path found. |
| `platform_monitors`, `platform_monitor_alerts`, `platform_monitor_sequences` | API delete / cascade | No retention; resolved alerts survive monitor deletion. |
| `platform_monitor_usage_metrics` | None | No Worker writer/prune found. |
| `platform_usage_gauges` | None | Kept by design; one point per changed value. |
| `platform_messaging_topics`, `subscribers`, `provider_catalog`, `messages` | API delete / project cascade | No retention for sent messages or delivery history beyond plans. |
| `platform_messaging_target_sessions`, `target_sequences` | User/session cascade | Derived from `account_profile.targets`; direct JSON writes can drift. |
| `platform_storage_buckets`, ready `platform_storage_files` | API delete / project cascade | Incomplete uploads are swept; ready object bytes are not auto-expired. |
| `platform_compute_resources`, `deployments`, variables, schedules, bundles, archives | API delete / project cascade | Ready deployments and artifacts stay until deleted; stuck builds are failed by `deletes.deployments`. |
| `platform_videos` and the seven video child tables | API delete / project cascade | No retention. |
| `platform_review_*`, `platform_reports`, `platform_insights` | API delete / project cascade | No retention; reviews outlive repository rows by design. |
| `platform_vcs_installations`, `_repositories`, `_detections` | API delete / project cascade | No retention; overlap with review installations. |
| `platform_user_photos`, `platform_team_photos` | Owner cascade + avatar routes | R2 object lifecycle is external; Admin API delete can leave bytes. |
| `platform_projects`, `platform_users`, `platform_teams`, `platform_memberships`, databases/collections/records | API delete cascade | Root entities; no TTL. |
| `platform_project_sequence`, `*_sequences` high-water tables | None | Monotonic counters; intentionally permanent. |
| `platform_jwt_session_owners` | None | Retained after session/user deletion by design. |
| `platform_legacy_identity_emails` | None | Legacy import data retained for the identity view. |
| `platform_oidc_jwks` | None | Global URL-keyed cache; rows are bounded by issuer count, not time. |
