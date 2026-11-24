# Concurrency, Transaction and Idempotence Audit — Rust Worker

- **Date:** 2026-11-24
- **Scope:** `crates/fullboard/worker/src/**` (269 Rust files), `crates/fullboard/worker/migrations/**` (`0001`–`0119`), and the reference behaviour in `src/Appwrite/**` where a comparison is needed.
- **Method:** Static, read-only source review. No Rust, SQL, migration, scenario, RFC or existing document was modified and no test or container was run. `docs/concurrency.md` is the only file written.
- **Status:** **Runtime verification pending.** The findings below are code-level. D1's documented batch atomicity and single-writer behaviour are assumed; the timing-dependent findings should be reproduced against a disposable D1 database before being treated as confirmed production defects.
- **Write-path count:** **89 distinct write paths in 12 families** (§2), spread over **189 `db.batch` call sites** and **665 SQL literal lines beginning with `INSERT`/`UPDATE`/`DELETE`** (a grep measure, not a semantic statement count).

---

## Executive summary

The Worker uses one D1 database (`PLATFORM`) for every tenant and treats `db.batch()` as its only transaction primitive. There is no explicit `BEGIN`/`COMMIT`, no D1 Sessions/read-replication use, and no row-level security: tenant isolation is the `project_id` predicate in every statement. Under that model D1 serializes writers, so a statement that combines a check and its write is atomic, and most write paths are correctly built around this fact: outbox rows are written in the same batch as the mutation, record writes carry a previous-response/mutation-token predicate, bulk writes compare snapshots, team removal of the last owner embeds the owner check in the `DELETE`/`UPDATE`, and transaction commit uses a finalization token plus a `status='pending'`/operation-count guard.

The audit found **no High finding**, **9 Medium** and **11 Low** risks. The most important data-integrity gap is identity-email ownership: `platform_identity_emails` is a non-unique `UNION ALL` view, every writer repeats the same check, and the reference's write-then-confirm protection is not reproduced. I found no current D1 request sequence that creates a duplicate identity email; the listed risk is the missing schema invariant and the legacy/import/future-writer surface, not a demonstrated live race. Two medium findings are behaviour differences rather than missing checks: OAuth session refresh exchanges a one-use refresh token before the D1 compare-and-swap, and a concurrent non-provider renewal returns 404 where the reference simply extends the session.

Storage and compute have the largest **partial-write** surface because R2/D1 are not one transaction. The Storage API itself keeps the row and bucket total in one trigger-backed batch, but the S3-compatible gateway updates the file row, bucket total and old-object GC ledger in separate transactions. Compute native builds hold a fixed 120-second lease with no heartbeat; a build that runs longer can be claimed twice, and the attempt counter can eventually fail a deployment whose original worker is still building.

There is **no generic request idempotency key**. Idempotence is achieved with natural keys (`project_id`+resource ID), unique constraints, the transaction finalization token, outbox IDs, VCS delivery IDs and provider/build leases. Mail delivery uses an at-most-once `uncertain` state: a crash after claiming a message loses the message rather than risking a duplicate, unlike the reference queue's retry behaviour.

The areas that looked most dangerous but are **correct under the D1 single-writer assumption** are listed in §8: team last-owner removal, console single-organization creation, record sequence allocation, record upsert retries, storage multipart locking, messaging plan cursors, webhook fan-out, VCS state claims, transaction append/commit, and the notification read flag. Several of them would become write-skew races on a future adapter with snapshot-isolated concurrent writers; this is called out as a portability risk, not a current D1 defect.

---

## 1. The transaction model this audit assumes

| Property | What the code relies on | Evidence |
|---|---|---|
| One writer | D1 serializes writes. Two statements that each contain their own check can be ordered, but a single statement (or one `db.batch`) cannot interleave with another writer. | All optimistic guards are expressed inside the writing statement, e.g. `records/writes.rs:736-788`, `teams/memberships.rs:661-699`. |
| Batch atomicity | `db.batch(statements)` runs all statements in one SQLite transaction; failure rolls the whole batch back. | `db.batch` call sites, e.g. `records/writes.rs:817-841`; `teams.rs:275`; `transactions/effects.rs:658-705`. |
| Primary reads | No `D1Database::with_session`, `first-primary` or bookmark is used anywhere in the Worker; reads are treated as primary reads. | `grep -rn "with_session\\|bookmark\\|first-primary" crates/fullboard/worker/src` returns no D1 use. |
| Outbox co-commit | An event-emitting mutation writes its `platform_outbox` row in the same batch, directly or through a trigger. | `platform_outbox` inserts in `records/writes.rs:810-816`, `teams.rs:270-275`, `storage/files/upload.rs:330-340`; trigger set in migrations `0001`–`0119`. |
| R2/Queue are outside | R2 puts/deletes, Queue sends and Durable Object calls are never part of the D1 transaction. | `storage/files/upload.rs:283-340`; `compute_builds.rs:223-263`; `webhooks/delivery.rs:256-433`. |
| `changes()` is implicit | Several batches gate a later statement on the row count of the immediately preceding DML (`WHERE changes()=1` / `>0`). SQLite does not count trigger changes in `changes()`, but the dependency is invisible to a reader. | `account/users/create.rs:190-194`; `teams.rs:275`; `project/function_executions/event_dispatch.rs:63-106`; `project/compute/uploads.rs:240-263`. |

### 1.1 Concurrency primitives actually used

| Primitive | Where it is used | Correctness condition |
|---|---|---|
| Atomic batch | Record writes, team writes, transaction commit, storage ready transition, outbox + audit. | Every statement in the batch must be independently guarded by the same predicate; a failed statement aborts all. |
| `INSERT ... ON CONFLICT` | Users, teams/memberships, storage files/parts, webhook deliveries, messaging plans/recipients/ledger, VCS jobs/locks, function event executions. | The conflict target must be the intended natural key. `ON CONFLICT DO NOTHING` without a target swallows any uniqueness violation, which is why `rejected()` re-reads the cause. |
| Unique index | `platform_users_email`, `platform_users_phone`, `platform_identities(project_id,provider,provider_uid)`, `platform_memberships(project_id,team_id,user_id)`, `platform_webhook_deliveries(outbox_id,webhook_id)`, `platform_vcs_state_locks`, `platform_messaging_delivery_recipients(delivery_key)`, `platform_messaging_push_ledger`, `platform_function_event_execution`, `platform_record_batch(token,id)`. | The index is not a substitute for the read-check when the row is a `UNION` view or a derived projection. |
| Optimistic predicate | Record single update: `mutation_token IS ?9 AND response = ?10`; record bulk: `snapshot_matches`; transaction: baseline/response plus `finalization_token`; session refresh: `response`, `provider_credentials` and lease nonce; storage S3: prior `object_key`; account contact: profile/password snapshot. | The predicate must be evaluated in the same statement as the write. A read followed by an unguarded write is a lost-update window. |
| Lease / lock | Storage multipart `lock_token`/`lock_until_ms` (120 s), compute build `lease` (120 s), webhook delivery `next_attempt_at_ms` (120 s), session refresh `nonce` (30 s), proxy hostname lease (120 s), filtered-operator run (600 s). | The owner must renew the lease for work that can outlive it, and completion must be fenced on the same token. |
| Cursor CAS | Messaging delivery plan `revision` + `cursor`; record operator run positions; worker job cursors. | The cursor update must be conditional on the revision read, or be monotonic; otherwise an old worker can move it backwards. |
| Idempotency key | No generic header. Natural keys are used: client-supplied IDs, `x-appwrite-id` for resumable storage/compute uploads, `transactionId`, VCS provider delivery IDs, `platform_outbox.id`, transaction `finalization_token`. | A retry with a new auto-generated ID is a new resource; the API does not deduplicate it. |

---

## 2. Write-path inventory

A write path here is a distinct API/job operation that issues at least one D1 write and can overlap another operation on the same project or row. Grouping is by module family; the count is by inspection of the route/worker entry points, not a count of SQL statements.

| Family | Paths | Representative code |
|---|---:|---|
| Account and identity | 11 | `account/authenticate.rs:184-340`, `account/users/create.rs:160-223`, `account/contact.rs:223-301`, `account/authenticate/native_oidc/store.rs:522-636` |
| Teams and memberships | 8 | `teams.rs:229-378`, `teams/memberships.rs:449-705`, `teams/memberships/invitation.rs:71-255`, `teams/memberships/invitation.rs:300-500` |
| Records | 9 | `records/writes.rs:632-841`, `records/writes/upsert.rs:13-124`, `records/writes/bulk.rs:35-607`, `records/writes/mutations.rs:55-390`, `records/writes/deletes.rs:249-448` |
| Sequence allocation | 12 | `migrations/0010_record_writes.sql:3-38`, `0011_catalog_writes.sql:8-60`, `0020_users_catalog.sql:9-35`, `0021_teams.sql:37-63`, `0101_target_sequences.sql:6-120`, `0056_compute_deployment_sequences.sql:1-20`, `videos/api.rs:155-165`, `reviews/**`, `alerts.rs` |
| Storage and S3 | 10 | `storage/files/upload.rs:34-349`, `storage/files/multipart.rs:71-497`, `storage/files.rs:190-243`, `storage/buckets.rs`, `s3.rs:296-510`, `s3.rs:1182-1225` |
| Messaging | 10 | `messaging/messages/writes.rs:380-470`, `messaging/dispatch.rs:90-135`, `messaging/dispatch/recipients.rs:135-372`, `messaging/dispatch/mqtt.rs:38-215`, `messaging/topics.rs:70-130`, `messaging/subscribers.rs:120-180`, `messaging/providers.rs` |
| Webhooks | 4 | `webhooks.rs:441-810`, `webhooks/delivery.rs:162-520` |
| VCS | 5 | `vcs.rs:1593-1862`, `vcs.rs:1930-1975`, `vcs.rs:4190-4260`, `vcs.rs:4730-4970` |
| Compute | 9 | `project/compute/uploads.rs:45-320`, `project/compute/duplicates.rs:35-260`, `compute_builds.rs:92-265`, `project/compute/activation.rs:100-200`, `project/compute/deployment_mutation.rs:35-160`, `project/compute/variables.rs`, `project/function_executions/jobs.rs:150-340` |
| Transactions | 5 | `transactions.rs:225-320`, `transactions/operations.rs:170-390`, `transactions/effects.rs:408-741` |
| Notifications | 2 | `notifications.rs:223-264`, `notifications.rs:728-782` |
| Sessions | 4 | `account/sessions.rs:215-430`, `account/sessions/refresh.rs:60-183` |

### 2.1 Path lists used for the count

- **Account and identity (11):** register/signup; email login new-user creation; phone login new-user creation; email-token/magic-URL new-user creation; anonymous user; admin/server user create; account name/preferences/password update; contact email update; contact phone update/verification; OAuth/OIDC identity link or upsert; user delete (with identity/credential cleanup).
- **Teams (8):** team create; team rename/prefs; team delete; membership create/invite; membership role update; membership delete; invitation accept; invitation mail dispatch.
- **Records (9):** create; upsert; update; delete; bulk create; bulk upsert; bulk update; bulk delete; filtered operator update/delete.
- **Sequences (12):** record; catalog (database/collection); user; team/membership; messaging topic; messaging message; messaging target; compute deployment; compute resource generation; video; review; monitor.
- **Storage and S3 (10):** bucket create; bucket update; bucket delete; single upload reserve/finalize; multipart part; multipart finalize; file metadata update; file delete; S3 put/copy; S3 delete.
- **Messaging (10):** message create; message update; message send/status; message delete; delivery-plan claim; recipient page/commit; MQTT ledger/publication append; message finalize; provider create/update; topic/subscriber create/delete.
- **Webhooks (4):** create; update; rotate secret; delivery claim/finish.
- **VCS (5):** state/receipt claim; installation upsert; installation delete; repository link sync; job insert/webhook fan-out.
- **Compute (9):** source upload part; duplicate deployment; build claim; build finish; deployment activate; deployment cancel/delete; build-object record/GC; function job claim/finish; compute resource variable write.
- **Transactions (5):** create; append operations; commit; rollback; prune/cleanup.
- **Notifications (2):** mark read; signed tracking pixel.
- **Sessions (4):** login session create; refresh reserve/exchange/save; non-provider renewal; session delete/expire.

Total: 11 + 8 + 9 + 12 + 10 + 10 + 4 + 5 + 9 + 5 + 2 + 4 = **89**.

---

## 3. Transaction boundaries, constraints and retry handling

### 3.1 Where the batch boundary is

Most multi-row operations are one batch: signup (`account/authenticate.rs:329-365`), server user creation (`account/users/create.rs:190-206`), team creation (`teams.rs:270-275`), membership changes (`teams/memberships.rs:690-703`), record writes (`records/writes.rs:817-841`), record bulk writes (`records/writes/bulk.rs:416-567`), record deletes (`records/writes/deletes.rs:390-433`), storage ready (`storage/files/upload.rs:330-340`), webhook mutations (`webhooks.rs:528`, `:695`, `:743`, `:770`), transaction commit (`transactions/effects.rs:658-705`), notifications read (single statement, `notifications.rs:250-259`), session refresh save (`account/sessions.rs:291-352`).

Operations that are deliberately **not** one batch are the R2/D1 sagas in §4: storage single upload (reserve → R2 put → re-auth → ready), multipart finalize (lock → part upload → transform → ready), S3 replacement (row update → bucket total/GC batch), compute build (claim → source/R2 → publish → finish), VCS receipt (claim → installation → outbox), and session refresh (provider exchange → D1 save). These are eventually consistent; they are not atomic, and their failure modes are analysed individually.

### 3.2 `INSERT ... ON CONFLICT` and unique constraints

| Natural key / constraint | Conflict handling | Path |
|---|---|---|
| `platform_users(project_id, email)` partial unique | `ON CONFLICT DO NOTHING`, then `rejected()` re-reads the cause | `account/users/create.rs:175-206`; migration `0017_identity.sql:17` |
| `platform_users(project_id, json_extract(profile,'$.phone'))` | pre-check + unique index; no `ON CONFLICT` needed for the normal path | `account/phone.rs:202-250`; migration `0020_users_catalog.sql:6` |
| `platform_identities(project_id, provider, provider_uid)` | `ON CONFLICT ... DO UPDATE` of response/metadata/credentials; **does not update `user_id`** | `account/authenticate/native_oidc/store.rs:561-566`; migration `0029_external_identities.sql:20` |
| `platform_memberships(project_id, team_id, user_id)` | targeted `DO UPDATE` when pending, then `ON CONFLICT DO NOTHING` | `teams/memberships.rs:579-589`; `teams/memberships/invitation.rs:82-94`; migration `0021_teams.sql:29` |
| `platform_storage_files(project_id,bucket_id,id)` | `DO NOTHING RETURNING object_key`; loser reads duplicate/bucket-change cause | `storage/files/upload.rs:257-275`; `storage/files/multipart.rs:119-136`; migration `0013_storage.sql` |
| `platform_storage_parts(object_key, number)` | `DO NOTHING`; a second writer checks the stored hash before accepting | `storage/files/multipart.rs:228-255` |
| `platform_webhook_deliveries(outbox_id, webhook_id)` | `DO NOTHING` in the outbox fan-out trigger | migration `0106_webhooks.sql:54-80` |
| `platform_vcs_state_locks(project_id, lock_key)` | `DO NOTHING RETURNING`, one winner | `vcs.rs:1851-1861`; migration `0112_vcs.sql:70-78` |
| `platform_vcs_jobs(project,provider,delivery_id,kind,resource_type,resource_id)` partial where delivery non-empty | `INSERT OR IGNORE` | `vcs.rs:4935-4960`; migration `0112_vcs.sql:122-124` |
| `platform_messaging_delivery_plans(project,message,sequence)` | `DO NOTHING`; message transition only when `changes()=1` | `messaging/dispatch.rs:104-134` |
| `platform_messaging_delivery_recipients(...delivery_key)` | `DO NOTHING`; delivery key is a JSON tuple | `messaging/dispatch/recipients.rs:241-266` |
| `platform_messaging_push_ledger(project,topic_sequence,message_id)` | `DO NOTHING` | `messaging/dispatch/mqtt.rs:165-181` |
| `platform_function_event_execution(event_outbox_id,project,function,function_sequence)` | `DO NOTHING` | `project/function_executions/event_dispatch.rs:62-103`; migration `0051_function_event_dispatch.sql:30-36` |
| `platform_record_batch(token, position)` | staging table; final batch deletes the token | `records/writes/bulk.rs:438-565` |

The one **missing database uniqueness invariant** is identity email ownership: `platform_identity_emails` is a `UNION ALL` view (`0029_external_identities.sql:27-31`), and `platform_identities` only has a unique `(project_id, provider, provider_uid)` key. Every consumer repeats a pre-check (users/create, authenticate, contact, login tokens, native OIDC, team invite). This is the subject of F-01/F-02.

### 3.3 Optimistic checks and their failure classification

| Path | Predicate | Losing writer result |
|---|---|---|
| Single record update | previous `response` + `mutation_token` (`records/writes.rs:736-778`) | write returns no row; if record still exists the caller loops at most 4 times, then `update_conflict` 409 (`:472-530`) |
| Record upsert insert race | `ON CONFLICT DO NOTHING`; loser reads `record_exists` and re-reads the winning record | retry up to 4, then 409; no duplicate row (`records/writes.rs:845-890`) |
| Bulk create/upsert | `snapshot_matches` computed in the staging statement; decision rejects `retry` | outer loop 4 times (`records/writes/bulk.rs:186-193`, `:438-465`) |
| Bulk filtered update/delete | selection and write are in the same batch, but there is no per-row previous-response predicate | last-write-wins; see F-18 |
| Transaction append | draft copy guarded by `t.operations = initial` (`transactions/operations.rs:326-359`) | retry the append, then 409 |
| Transaction commit | `status='pending'`, `expires_at_ms >= now`, `operations = count`, `finalization_token` (`transactions/effects.rs:651-654`) | `Ok(None)` and a bounded retry, then 409 |
| Session refresh | `response = old`, `provider_credentials IS old`, lease nonce (`account/sessions.rs:291-302`; `account/sessions/refresh.rs:92-104`) | provider path 409; non-provider path 404 (F-03/F-04) |
| S3 object replacement | previous `object_key` + `state='ready'` (`s3.rs:356-363`) | 500 internal error; the unreferenced new object is queued for GC (`:381-385`) |
| Account contact update | full profile, password snapshot, security nonce (`account/contact.rs:280-300`) | 409 `general_conflict` after a collision re-read (`:330-360`) |
| Webhook update/rotate | none (`webhooks.rs:619-810`) | last-write-wins (F-12) |
| Notification read | none (`notifications.rs:250-259`) | idempotent; last-write-wins on a boolean (no issue) |

### 3.4 Leases, locks and cursors

| Object | Lease/claim | Renewal | Completion fence |
|---|---|---|---|
| Storage multipart file | `lock_token`, `lock_until_ms = now+120s` (`storage/files/multipart.rs:153-178`) | `lock()` refreshes `reserved_until_ms` and the 120 s lease on every chunk | `ready` UPDATE requires `lock_token` (`:467-475`); release clears it (`:494-501`) |
| Compute native build | `platform_compute_build_intents.lease`, 120 s (`compute_builds.rs:19`, `:95-112`) | **none during the build** | `finish`/artifact/outbox statements require the same lease (`compute_builds.rs:70-74`, `:209-263`) |
| Webhook delivery | `status='sending'`, `next_attempt_at_ms = now+120s` (`webhooks/delivery.rs:162-184`) | none; HTTP timeout is 15 s | completion updates by `id` only, **not** by a claim token (`:418-433`, `:454-510`) |
| Session refresh | `platform_session_refresh` row with 30 s nonce (`account/sessions/refresh.rs:92-120`) | none | `save_renewal` requires the nonce (`account/sessions.rs:297-302`), then deletes the lease (`:349-351`) |
| Proxy hostname | `lease_id`/`lease_until_ms`, 120 s (`project/proxy/jobs.rs:65-80`) | none | every edge/D1 step matches `domain, claim_id, lease_id` (`:19`, `:198-214`, `:239-246`) |
| Filtered operator run | `platform_record_operator_runs.expires_at_ms`, 600 s (`records/writes/mutations/filtered_operators.rs:51-65`) | none | verify compares every captured row and token before publishing (`:144-170`) |
| Worker job interval | `platform_worker_jobs.last_started_ms` (`workers/mod.rs:62-90`) | n/a | written after the task, not as a lease (F-20) |
| Stats cursor | `platform_worker_jobs.cursor` (`workers/stats.rs:134-138`) | n/a | plain overwrite, not CAS (F-16) |

### 3.5 Idempotency and retry classification

**Idempotency.** There is no generic `Idempotency-Key`, request ID or response cache. Retries are safe only where a natural key or state guard exists:

- client-supplied IDs and `ON CONFLICT` for users/teams/files/records/webhooks/messages;
- outbox ID + `platform_event_log` unique insert for event fan-out (`events.rs:386-405`);
- VCS provider delivery ID + partial unique index for jobs;
- transaction `finalization_token` and status guard;
- build lease and deployment/source sequence;
- `x-appwrite-id` for chunked storage and compute uploads.

A retry that generates `id.unique()` creates a second resource. This matches the reference API's lack of a generic idempotency header, but it is a client-visible risk (F-19).

**Retry classification.**

| Consumer/task | Classification | Consequence |
|---|---|---|
| `events::consume` | every error calls `retry()`; there is no permanent/transient split and no dead-letter queue (`events.rs:314-430`) | a malformed/deterministic message burns Cloudflare retries; Cron recovery is the only fallback |
| Webhook `drain` | failure outcome is classified by HTTP status/transport and retried with exponential backoff up to `_APP_WEBHOOK_MAX_FAILED_ATTEMPTS` (default 10); then the webhook is disabled (`webhooks/delivery.rs:454-519`) | a permanently failing receiver consumes its attempts and disables the webhook |
| Compute build | lease expiry requeues; `attempts > 5` fails the deployment (`compute_builds.rs:140-160`) | a build over 120 s can be counted as a retry by a second worker (F-05) |
| Team invite/account token/MFA mail | `pending` is retried; `sending` older than 120 s becomes `uncertain`, which is never selected again (`teams/memberships/invitation.rs:184-208`; `account/email_tokens/delivery.rs:46-59`; `account/mfa/delivery.rs:33-44`) | at-most-once: no duplicate, but a crash after claim loses the mail (F-09/F-10) |
| Record write/upsert | 4 attempts, then 409 (`records/writes.rs:472-530`) | contention is visible to the caller, no data loss |
| Transaction append/commit | 4 attempts, then 409 (`transactions/operations.rs:190-235`; `transactions/effects.rs:424-450`) | same |
| Session refresh | provider conflict 409; non-provider CAS miss 404; no retry | F-03/F-04 |

---

## 4. Findings

Every finding is stated against the current source. "Reference" says whether the PHP reference behaviour is reproduced, not whether the finding is severe.

### F-01 — Medium — Identity-email ownership has no schema-level uniqueness and no post-write confirmation

**Files:** `crates/fullboard/worker/src/account/authenticate/native_oidc/store.rs:66-72` (`EMAIL_FREE`), `:179-196` (account resolution/email checks), `:476-497` (existing-account `UPDATE ... WHERE`), `:351-390` (existing identity reuses the stored response and does not write a new `providerEmail`), `:561-566` (identity upsert); `crates/fullboard/worker/migrations/0029_external_identities.sql:24-31` (`platform_identity_emails` view); reference `src/Appwrite/Utopia/Database/Documents/User.php:611-643` and `src/Appwrite/Platform/Modules/Account/Base.php:484-498`.

**Scenario.** The OAuth write path currently checks a *new* identity's email against `platform_identity_emails` in the same statement (`EMAIL_FREE`). The shortcut `hasIdentity AND activeId IS NULL` is not a current bypass: when the incoming provider/uid identity already exists, `identity()` at `store.rs:351-390` reuses the stored response and does not replace `providerEmail`. A concurrent same-provider sign-in is serialized by D1, and the second batch sees the first identity through the `resolved` CTE (`store.rs:23-38`, `:500-510`). I found no current request sequence that duplicates an identity email race under D1.

The invariant is still not a database invariant. `platform_identity_emails` is a `UNION ALL` view over `platform_legacy_identity_emails` and `lower(provider_email)`; both source tables allow the same `(project_id, email)` for different users (`0017_identity.sql:24-31` only keys `(project_id,user_id,email)`). A legacy/imported duplicate, a future identity writer, or a non-serialized adapter can therefore create two owners with no error. The reference compensates for exactly that class of race by reading ownership again after the write and deleting the losing identity (`User::linkIdentity`); the Rust path has no equivalent post-write confirmation or schema constraint.

**Impact.** If a duplicate already exists in legacy data, or is introduced by a future writer, `RESOLVE` in `store.rs:23-38` picks a user by identity email (`ORDER BY origin, preference, id`) and can link a new provider to the wrong account. That is an account-identity confusion confined to one project, not a cross-tenant read/write. Under current D1 code paths the risk is latent rather than demonstrated.

**Reference.** Not reproduced. `User::linkIdentity` does write-then-confirm (`User.php:611-643`); `upsertIdentity` drops a newly created user on a duplicate (`Base.php:484-498`). The Rust port relies only on pre-checks in each writer.

**Fix.** Materialize an owner table with a unique `(project_id, lower(email))` key and a trigger that permits additional identities only for the same `user_id`; or add a unique owner row per project/email that is updated transactionally with each identity insert. Add a backfill/report query for duplicate `(project, lower(provider_email))` owners and, for defence in depth, a post-commit confirmation like the reference.

---

### F-02 — Medium — The same identity-email predicate is duplicated across seven writers and can drift

**Files:** `crates/fullboard/worker/migrations/0029_external_identities.sql:24-31`; `crates/fullboard/worker/migrations/0017_identity.sql:24-31`; check sites at `account/users/create.rs:181`, `account/authenticate.rs:401`, `account/contact.rs:24`, `account/authenticate/login_tokens.rs:292`, `account/authenticate/native_oidc/store.rs:67` and `:415`, `teams/memberships.rs:365`.

**Scenario.** The ownership rule is expressed seven times as a `SELECT EXISTS` against the view. A new identity/user/import writer that omits or moves the check outside its write statement can create a second owner. A future change to the view (adding a provider-side alias, for example) must be reflected in all seven predicates and in the reference's post-write confirmation. There is no unit or schema test that enumerates the writers or asserts the invariant.

**Impact.** Drift is easy: the same class of bug that the reference fixes with one `confirmIdentity()` method would require seven coordinated edits here. This is a maintainability/correctness risk that supports F-01; it is not an independent current race.

**Reference.** Not reproduced as a single enforcement point. The reference centralizes the rule in `User::linkIdentity`/`confirmIdentity` (`User.php:611-643`); the Rust port spreads it across modules.

**Fix.** Centralize the check in a database trigger or a single domain method used by every identity writer, and add a deployment check for duplicates. At minimum add a test that writes an identity for a second user with the same email and asserts the rejection on every route.

---

### F-03 — Medium — OAuth refresh exchanges a one-use token before the D1 compare-and-swap; a CAS miss or transient D1 failure loses the rotated token

**Files:** `crates/fullboard/worker/src/account/sessions/refresh.rs:92-152` (lease + provider exchange), `crates/fullboard/worker/src/account/sessions.rs:291-357` (D1 save and CAS); reference `src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/Update.php:128-157`.

**Scenario.** Request R1 reserves the 30 s lease, exchanges the provider refresh token (a one-use credential), and then calls `save_renewal`. If the session row has changed (another session update, a contact/device update that rewrote the response, or a prior refresh that committed between the reserve and save), the `UPDATE ... WHERE response = ?11 AND provider_credentials IS ?13 AND lease` matches zero rows. `save_renewal` returns `refresh::conflict()` and `renew` releases the lease. The provider has already invalidated the old refresh token; D1 still holds it. A retry with the old token fails at the provider, so the session can never refresh again. The same loss occurs if the D1 batch itself fails transiently after the exchange.

**Impact.** A user with an OAuth session is forced to sign in again; for providers that rotate refresh tokens and revoke the old one, the failure is permanent until re-authentication. The lease does prevent two concurrent exchanges, but it does not make the exchange/save pair atomic.

**Reference.** Partially reproduced. The reference also exchanges before `updateDocument` and has no retry/rollback, so the underlying ordering risk exists. The Rust port adds a 30 s lease, a snapshot CAS and a 409/404 classification, which makes the conflict path more common than the reference's last-write-wins update; the CAS-specific loss is not reproduced.

**Fix.** While the lease is held, preferentially apply the new sealed credentials rather than failing on the response snapshot. On a CAS miss, retry the D1 save with a fresh read (the rotated token is the only one that can work), and do not release the lease until the save has been attempted with a bounded retry. Persist a `pending rotation` state before the provider exchange so a recovery task can detect and complete/repair it.

---

### F-04 — Medium — Concurrent non-provider session renewal returns 404 instead of extending the session

**Files:** `crates/fullboard/worker/src/account/sessions.rs:270-357` (`save_renewal` CAS and `missing()`), `:215-268` (`renew` read); reference `src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/Update.php:109-157`.

**Scenario.** Two requests renew a non-OAuth session with no provider refresh token. Both read the same `RenewalSnapshot`. R1 updates the response (`expire`, `$updatedAt`); R2's `UPDATE ... WHERE response = ?11` no longer matches and the code returns `missing()` (404), even though the session still exists and R2 only wanted to extend it. A client that treats updateSession 404 as a signed-out state can log the user out.

**Impact.** Spurious 404/session-invalid responses under normal retry concurrency; no data corruption, but a visible authentication failure. The reference does not have this CAS, so the second request simply extends the session.

**Reference.** Not reproduced. The reference calls `updateDocument('sessions', ...)` after loading the session and lets the later write win.

**Fix.** Distinguish a CAS miss from a deleted row: re-read the session by `(project,user,id)` under `ACTIVE_ACCOUNT`; if it exists and the lease/nonce is still ours, retry the update (or return the current session), and only return 404 when the row is actually gone. Alternatively drop the response snapshot for the non-provider path and use `expires_at_ms = max(...)` plus a session-row revision.

---

### F-05 — Medium — Compute native-build lease is fixed at 120 s and is never renewed

**Files:** `crates/fullboard/worker/src/compute_builds.rs:19` (`LEASE_MS`), `:92-121` (claim), `:139-184` (source download/digest), `:187-263` (artifact publication/finalize); `compute_builds/artifacts.rs:108-220`.

**Scenario.** A build that spends more than 120 s in `artifacts::prepare` (large source, many R2 parts, Node bundling, site asset uploads) still holds a lease that has expired. `compute_builds::scheduled` selects the intent (`:76-89`) and queues it again. A second consumer claims it (`:95-112`), increments `attempts`, and starts the same build. The first worker's `finish` is correctly fenced by its lease and becomes a no-op; the second builds again and wins. If this repeats, `job.attempts > 5` marks the deployment failed (`:140-160`) even while a worker is still actively building.

**Impact.** Duplicate CPU/R2 work and deployment latency; a valid build can be reported failed after repeated lease expiry; orphaned artifact objects are cleaned by the build-object GC eventually, but the duplicate cost remains. The old worker may continue uploading objects after the second worker has already published a different artifact.

**Reference.** Not reproduced as a 120 s lease. The reference build worker consumes a queue message and updates `status` to `processing` with a conditional update (`src/Appwrite/Platform/Modules/Functions/Workers/Builds.php:240-258`); it does not use this fixed seven-phase lease. The Rust lease is an improvement for crash recovery but needs a heartbeat.

**Fix.** Renew `lease_until_ms` after source download, after bundle/asset upload, and before the finish batch (and optionally on a timer during long loops). Alternatively set the lease to the maximum build wall time and make the scheduled sweep skip `build_started_at_ms + timeout + grace`. Keep the finish fence on the original lease only if a newer claim has not superseded it (compare-and-swap on `lease`).

---

### F-06 — Medium — S3 object replacement updates the file row, bucket total and GC ledger in separate transactions

**Files:** `crates/fullboard/worker/src/s3.rs:356-409` (row update followed by a separate total/GC batch), `:437-477` (new object insert then ready), `storage/files.rs:206-221` (Storage API update), migration `0013_storage.sql:40-57` (bucket total trigger).

**Scenario.** `put_object` for an existing key writes a new R2 object, then `UPDATE platform_storage_files ... WHERE object_key = prior AND state = 'ready'` succeeds. It then runs a second batch that adjusts `platform_storage_buckets.response.$.totalSize` and queues the prior object in `platform_storage_gc` (`:387-409`). If that second batch fails, or the isolate dies between the two batches, the file row points at the new object but the bucket total is unchanged and the prior object is never queued for deletion. A retry that later replaces the same row will subtract the *new* prior size, so the earlier delta is permanently lost.

**Impact.** Bucket `totalSize` drifts from the sum of ready files, which affects quota/billing and any UI that reads the field; the old object leaks in R2 until some unrelated deletion/GC path happens to find it. The row update itself is guarded, so this is not a lost row update; it is a multi-statement partial write.

**Reference.** Partially reproduced. The Storage API's `platform_storage_file_ready`/`platform_storage_file_cleanup` triggers keep the row and total in the same statement (migration `0013_storage.sql:40-70`), which is the invariant to preserve. The S3-compatible gateway has no reference equivalence; its manual total adjustment does not preserve that invariant.

**Fix.** Put the file-row update and the bucket-total/GC statements in one `db.batch`, using `changes()=1` from the row update to gate the total adjustment and the GC insert. For a new object, use the same batch for the insert and ready transition (the ready trigger already handles the total). Add a reconciliation job that compares `totalSize` with `sum(sizeActual)` per bucket and queues orphaned object keys.

---

### F-07 — Medium (conditional) — Transaction commit is one unbounded D1 batch

**Files:** `crates/fullboard/worker/src/transactions/effects.rs:658-705` (batch assembly), `:481-657` (revalidation/replay), `crates/fullboard/worker/src/transactions.rs:30` (`MAX_OPERATIONS = 100`), `:424-450` (bounded retry).

**Scenario.** A transaction may contain 100 logical operations. `commit_batch` adds, per operation, the status query, a possible `query::prepare` set of statements, delete-effect planning, the transition, replay `write`/`capture`/`delete` per operation, relation statements, nested statements, cleanup and event/audit statements. A large transaction with relationships, nested documents and a cascade can produce hundreds to thousands of statements and large bound payloads in one `db.batch`. D1's per-batch statement count, SQL statement size, bound-parameter and response limits are finite; if any is exceeded, the whole batch fails and the transaction remains `pending`. The retry loop can only repeat the same oversized commit.

**Impact.** A valid large transaction can become uncommittable (until it expires), even though each individual operation is valid. The failure is a 500/error from `commit_batch` rather than a 409/limit error the client can act on. This is conditional on the actual D1 limit and payload size; no runtime measurement was performed here.

**Reference.** Not reproduced. The reference commits in a database transaction without a single-statement/batch cap; the D1 port introduces the limit.

**Fix.** Measure the batch against D1's documented limits before executing; enforce a lower operation/relation/nested limit at stage time, or split the commit into a durable `committing` state with idempotent chunks (preserving the finalization token and making each chunk safe to retry). Never silently retry a batch that is known to exceed the limit.

---

### F-08 — Medium — VCS receipt is consumed before the installation and its outbox are written

**Files:** `crates/fullboard/worker/src/vcs.rs:1827-1841` (claim lock, owner lookup, `upsert_installation`, `write_outbox_installation`), `:1851-1861` (`claim_lock`), `:1868-1905` (`write_outbox_installation`).

**Scenario.** `claim_lock` inserts the receipt key and commits. `upsert_installation` and `write_outbox_installation` are separate statements. If either fails (transient D1 error, unique provider/installation conflict, outbox insert error) or the isolate dies between them, the callback returns an error and the receipt is already marked used. The provider/user cannot retry the same callback: the next attempt returns "The installation receipt was already used." The installation is never attached, and the outbox audit is missing.

**Impact.** A transient failure becomes a permanent installation failure requiring a new provider installation flow. It is a classic partial-write/claim-before-work problem; the lock is correct for replay protection but is not released on failure.

**Reference.** Likely partial. The reference also uses a one-time receipt/state claim, but the exact write ordering should be compared; the Rust path is clearly non-atomic and does not release the claim. Mark as not verified against the reference.

**Fix.** Claim the receipt and perform the installation upsert + outbox insert in one D1 batch (the claim can be the first statement and the write gated on it), or store a receipt state `pending`/`done` and let the same receipt retry while `pending`; only reject `done`. On failure, delete the claim if the installation was not written.

---

### F-09 — Medium — Team invitation mail `uncertain` is terminal; a crash after claim loses the invitation

**Files:** `crates/fullboard/worker/src/teams/memberships/invitation.rs:184-215` (sweep only selects `pending`; `sending` older than 120 s becomes `uncertain`), `:217-255` (claim → send → update); migration `0021_teams.sql` (`platform_team_invite_mail` state check).

**Scenario.** A worker claims a pending invitation (`state='sending'`, attempt timestamp), then the isolate crashes before `mailer.send` returns or before the completion update. The next sweep marks the row `uncertain` after 120 s. Because the job query filters `state='pending'` only, the row is never sent again, even though no mail was sent. If the mail was sent and only the completion update was lost, the same state correctly prevents a duplicate; the problem is that the two cases are indistinguishable.

**Impact.** Invited users silently never receive an invitation; the only recovery is to re-invite (which rotates the digest/link). This is an availability/onboarding failure, not a duplicate-send.

**Reference.** Not reproduced if the reference mail worker retries the queued job. The reference's `worker-mails`/queue path is expected to retry; the Rust D1 state machine chooses at-most-once.

**Fix.** Add a pre-send/send-result distinction (e.g. `sending` with a provider idempotency key or a deterministic Message-ID) and allow a bounded retry of `sending`/`uncertain` when no `message_id` was recorded. If exactly-once is impossible, expose a resend operation and surface uncertain rows to the console.

---

### F-10 — Low — Account email-token and MFA mail `uncertain` state is also terminal

**Files:** `crates/fullboard/worker/src/account/email_tokens/delivery.rs:36-59` (mark uncertain; select only `pending`), `:70-110` (claim/update); `crates/fullboard/worker/src/account/mfa/delivery.rs:27-44` (same), `:55-80` (claim/update).

**Scenario.** Same as F-09 for login/magic-link and MFA OTP messages. A crash after the `sending` claim but before the provider accepts the message leaves an `uncertain` row that no sweep selects; the user cannot receive the token and must request a new one. A crash after acceptance and before the completion update is safe from duplicates but still leaves the row uncertain.

**Impact.** Lost login/verification mail; a transient isolate failure becomes a failed login attempt. Lower than F-09 because the user can request another token, and rate limits may delay that.

**Reference.** Not reproduced if the reference queue retries; the Rust at-most-once choice is deliberate but undocumented in the API.

**Fix.** Same policy as F-09: retry when no provider receipt exists, or record a provider message ID before sending where the provider supports an idempotency key. Add an operator-visible count of uncertain rows.

---

### F-11 — Low (conditional) — Webhook completion is not fenced by the claim token

**Files:** `crates/fullboard/worker/src/webhooks/delivery.rs:162-184` (claim), `:418-433` (delivered update by `id`), `:454-510` (failure update by `id`).

**Scenario.** `claim` leases the row by moving `next_attempt_at_ms` 120 s forward and setting `status='sending'`. The HTTP timeout is 15 s, so normally the claim is safe. If the isolate is suspended for more than 120 s (edge hiccup, CPU pause, a fetch that ignores AbortSignal), a second drain can claim the same row and send it. The first worker then completes and updates by `id` only: it can overwrite the second worker's `delivered`/`failed` result, reset `next_attempt_at_ms`, increment `attempts` twice, and change the webhook's `attempts`/`logs` out of order.

**Impact.** Duplicate receiver calls (at-least-once is normal, but here the state can also lose a retry), inconsistent attempt counters/logs, and a webhook that is disabled based on a stale outcome. The window is narrow but not impossible.

**Reference.** Partially reproduced. Any at-least-once delivery can duplicate; the reference has no claim-token fencing either if it updates a document by ID. The Rust ledger makes the stale overwrite observable.

**Fix.** Add a `claim_token`/`claim_until_ms` column (or use `attempts` as a version) to `platform_webhook_deliveries` and include it in every completion/failure `WHERE`; a stale worker's update should be a no-op. Consider an `X-Appwrite-Delivery` header so receivers can deduplicate.

---

### F-12 — Low — Webhook update and secret rotation are last-write-wins and can return a secret that was not stored

**Files:** `crates/fullboard/worker/src/webhooks.rs:619-712` (update), `:755-798` (rotate), `:802-810` (delete).

**Scenario.** Two admins PATCH the same webhook concurrently. Each loads the current row, then issues an unguarded `UPDATE ... WHERE project_id=?1 AND id=?2`; the later write wins, so the earlier admin's URL/events/description silently disappear. In `rotate`, each request seals a different secret and updates the row; the first response returns secret A, but the row ends with secret B. The receiver configured with A will reject signatures.

**Impact.** Lost admin changes and a client holding a secret that is not the stored one; webhook delivery failures that look like receiver bugs. Reference `updateDocument` is also last-write-wins, but the secret response mismatch is a Rust-specific consequence of returning the caller's clear secret rather than the persisted row.

**Fix.** Add an `updated_at`/`revision` CAS to update/rotate and return 409 on a stale write. For rotate, read back the stored row (or perform the update first and return the sealed secret only after it commits) so the response always matches D1.

---

### F-13 — Low — VCS job deduplication depends on a provider delivery ID; absent IDs create duplicate jobs

**Files:** `crates/fullboard/worker/src/vcs.rs:4190-4215` (delivery header extraction), `:4935-4960` (`INSERT OR IGNORE INTO platform_vcs_jobs`), migration `0112_vcs.sql:122-124` (unique index `WHERE delivery_id <> ''`).

**Scenario.** For providers or requests where the delivery header is absent or empty (`Provider::Entire` uses `x-entire-delivery`; a malformed Gitea/GitLab request can also omit its delivery header), `insert_job` inserts rows with `delivery_id = ''`. The unique index excludes empty delivery IDs, so every redelivery inserts a new job. For a push event, the `event_delivery` is also empty, so all resource/branch jobs are independent rows. If a consumer is added, it will build the same commit twice.

**Impact.** Duplicate VCS jobs/builds and duplicate work. There is currently no consumer for `platform_vcs_jobs` (the data-model notes this), so the immediate impact is duplicate rows and future double builds rather than present double work.

**Reference.** Not verified; the reference likely keys webhook jobs by delivery/branch. The empty-ID gap is Rust-specific because of the partial unique index.

**Fix.** When the provider delivery ID is empty, derive a stable fallback from the request signature/body hash plus event name and resource ID, and use it in `delivery_id`; or make the partial index cover empty IDs with a body digest column. Add a cleanup for already duplicated empty-ID jobs.

---

### F-14 — Low — VCS `installation.deleted` fan-out is not delivery-claimed and can remove a reconnected installation

**Files:** `crates/fullboard/worker/src/vcs.rs:4735-4746`.

**Scenario.** An `installation.deleted` webhook is verified, then `fan_out` selects every installation with `(provider, provider_installation_id)` and deletes each row. The delivery ID is not recorded for this branch (only push/pull-request jobs use `insert_job`). A provider redelivery of an old deletion, or a replay of a captured request, can delete an installation that the project reconnected after the original event. The deletion also cascades repositories/detections.

**Impact.** Loss of VCS integration metadata and linked CI resources for one or more projects (the fan-out is intentionally cross-project by provider installation ID). It is a replay/reconnect race rather than a concurrent write to the same row.

**Reference.** Not verified; the reference may also treat provider deletion as authoritative. The absence of a delivery claim is the risk.

**Fix.** Record the deletion delivery ID in a claim table (or reuse `platform_vcs_jobs` with a `kind='installation'` row) and ignore a duplicate; before deleting, verify the installation's provider state or require a fresh signed event. Consider limiting fan-out to the installation owner/project rather than every project with that provider ID.

---

### F-15 — Low — Notification read permission is checked before the update, not inside it

**Files:** `crates/fullboard/worker/src/notifications.rs:223-264`.

**Scenario.** `update` reads the notification and its stored permissions, checks `own` or `read`+`update`, then issues `UPDATE ... WHERE project_id='console' AND id=?2` with no permission predicate and no revision. If the stored permissions/recipient are changed concurrently (an admin operation or a future route), the update still succeeds after the access check. Two permitted readers also race on the boolean; last-write-wins is harmless for a boolean but the model has no revision.

**Impact.** Low: marking read after access revocation, and non-deterministic read state if a caller toggles `read` concurrently. There is no cross-tenant effect (`project_id='console'`), and the read flag is not security-critical. The same row is normally immutable in the current API, so this is hardening.

**Reference.** Not reproduced exactly; the reference `updateDocument` enforces document permissions at write time. The Rust pre-check is weaker.

**Fix.** Embed the permission/own predicate in the `UPDATE ... WHERE` and use `changes()`/`RETURNING` to distinguish 404/401; add a `revision` if notification metadata becomes mutable.

---

### F-16 — Low — Worker stats cursor is overwritten without CAS and can regress under overlapping Cron runs

**Files:** `crates/fullboard/worker/src/workers/stats.rs:109-139`, `crates/fullboard/worker/src/workers/ledger.rs` (`set_cursor`), `crates/fullboard/worker/src/workers/mod.rs:62-90`.

**Scenario.** `resources()` reads the cursor, processes a page of 50 projects, then calls `ledger::set_cursor(NAME, next)` unconditionally. Two overlapping Cron invocations can read the same cursor; a delayed invocation can write its older `next` after a newer invocation advanced the cursor. The same pattern exists for other gated tasks that keep a cursor. The gauge insert has a `NOT EXISTS` newest-value guard, so duplicate gauge points are avoided, but the page is reprocessed and other tasks may repeat expensive scans.

**Impact.** Extra work and repeated pages, not data loss. It is a stale-read/lost-update on the scheduler's cursor; the worst case is a loop that keeps revisiting an old page under sustained overlap.

**Fix.** Make the cursor update monotonic/CAS: `UPDATE ... SET cursor=?new WHERE name=?name AND cursor=?old`, or compute `max(cursor, ?new)` and retry on 0 rows. Add a single-flight lease for the scheduler invocation itself.

---

### F-17 — Low — `changes()` chaining across batch statements is implicit and fragile

**Files:** `crates/fullboard/worker/src/account/users/create.rs:190-194` (audit `WHERE changes()=1`), `crates/fullboard/worker/src/teams.rs:270-275` (membership insert `WHERE EXISTS team mutation_id`), `crates/fullboard/worker/src/project/function_executions/event_dispatch.rs:63-106` (`saved` → `executions` `changes()=1` → `queued` `changes()>0`), `crates/fullboard/worker/src/project/compute/uploads.rs:240-270` (`INSERT` → `UPDATE` → `intent` `changes()=1`).

**Scenario.** A batch relies on the row count of the previous DML statement, often through `changes()` embedded in a `SELECT`/`INSERT` that is several statements later. This is correct only if no intervening statement changes the count and SQLite's trigger-counting semantics remain as assumed. Adding a trigger, splitting a batch, or moving a statement silently changes whether the audit/outbox/job is written. A future adapter with different `changes()` semantics breaks the same code.

**Impact.** Missing or duplicated outbox/audit/job rows that are hard to detect: the primary mutation succeeds, but the derived event/queue row disappears. There is no test that locks the `changes()` dependency.

**Fix.** Prefer the record-write pattern: a token row with an `EXISTS(token)` gate, or `RETURNING` plus a Rust-side decision, instead of `changes()` across statements. Add a batch-level invariant test per route that asserts one outbox/job per successful mutation.

---

### F-18 — Low — Filtered bulk record updates/deletes have no per-row precondition; last writer wins

**Files:** `crates/fullboard/worker/src/records/writes/mutations.rs:270-390` (selection + staging + write in one batch), `crates/fullboard/worker/src/records/writes/deletes.rs:249-448` (single delete without previous-response predicate), `crates/fullboard/worker/src/records/writes.rs:736-778` (single update does have the mutation-token predicate).

**Scenario.** A bulk update selects rows by query inside the batch and overwrites them; a concurrent single update can commit before or after. The single update has a previous-response/token predicate and will retry; the bulk update does not. If the single update commits first, the bulk update overwrites it; if the bulk update commits first, the single update retries against the new row. The final state depends on commit order, not on the caller's read version. The same applies to a delete racing an update: the delete removes the row regardless of the update's version.

**Impact.** A client that read a row, then performed a filtered bulk update, can overwrite a newer single-row change. The reference bulk update also applies a query without a per-row precondition, so this is likely reproduced behaviour, but the port should document it because the single-row API is optimistic while the bulk API is not.

**Fix.** Document the last-write-wins semantics. If stronger semantics are wanted, allow an optional `$updatedAt`/mutation-token precondition for bulk update/delete and report a per-row conflict count; otherwise keep the current parity.

---

### F-19 — Low — No generic request idempotency key; retries with auto-generated IDs duplicate resources

**Files:** no `Idempotency-Key`/idempotency table in `crates/fullboard/worker/src`; the only client retry keys are `x-appwrite-id` for chunked uploads (`storage/files/upload.rs:99-106`, `project/compute/uploads.rs:72-80`) and explicit resource IDs/transactions.

**Scenario.** A client sends `POST /v1/...` with `id.unique()`, the response is lost, and the client retries. The second request generates a new ID and creates a second user/team/message/deployment/webhook. Natural keys only help when the client supplies the ID; there is no request-level dedupe. This is normal Appwrite API behaviour, but it interacts badly with the at-most-once mail and the at-least-once queue.

**Impact.** Duplicate resources, duplicate messages/deployments, and inconsistent client state after a timeout. Not a data race, but an idempotence gap the audit is required to report.

**Reference.** Reproduced; the reference also lacks a generic idempotency key. The port should not claim stronger semantics.

**Fix.** Optionally accept an `Idempotency-Key` on mutating routes, store `(project, key, method, path, request_hash) → response` in D1, and return the stored response for a repeated key. Do not make it mandatory; document the natural-ID alternative.

---

### F-20 — Low — Overlapping Cron invocations run the same maintenance task concurrently; the ledger is not a lease

**Files:** `crates/fullboard/worker/src/workers/mod.rs:62-90`, `crates/fullboard/worker/src/events.rs:32-190`, `crates/fullboard/worker/src/workers/ledger.rs`.

**Scenario.** `load()` reads the last start times into a map; `run()` updates only the in-memory map before executing and writes `platform_worker_jobs` after the task. A second Cron invocation can load the old times before either writes and run the same task. Most sweeps are idempotent (bounded deletes, `NOT EXISTS` guards), and the code comments acknowledge this, but several tasks do real work: `stats.resources` scans projects, mail sweeps claim rows, and proxy/build recovery can enqueue duplicate wakes. The write of the job record is itself a second transaction after the work, so a crash repeats the task.

**Impact.** Duplicate background work and load spikes around long Cron ticks; the database results are mostly idempotent, but the compute/mail side effects can duplicate or be delayed. The design has no single-flight/lease for the scheduler.

**Fix.** Write a scheduler lease row (`last_started_ms`, `lease_until_ms`, owner) with an atomic `UPDATE ... WHERE lease_until_ms < now` before running the matrix, or rely on a Durable Object alarm for single-flight. Keep the work idempotent and treat the ledger as observability, not mutual exclusion.

---

## 5. Race scenario matrix

| Scenario | Tested path | Current result | Reference | Verdict |
|---|---|---|---|---|
| Lost update between two single record updates | `records/writes.rs:736-778` | previous response+mutation token; loser retries (4×) and 409s | optimistic document update/retry | **Reproduced**, safe |
| Lost update between a single update and a filtered bulk update | `records/writes/mutations.rs:270-390` | bulk has no per-row predicate; last writer wins | bulk query update last-write | **Likely reproduced**, intentionally weaker (F-18) |
| Delete racing update | `records/writes/deletes.rs:249-448` | delete removes by ID and schema/ACL guard; no version check | delete by ID | **Reproduced**, expected |
| Lost update between two record creates of the same ID | `store` insert `ON CONFLICT DO NOTHING` + `record_exists` | one wins; loser gets duplicate response | unique ID conflict | **Reproduced**, safe |
| Lost update between two upserts of the same ID | `records/writes/upsert.rs:13-124` | snapshot + insert race; loser re-reads and updates | upsert semantics | **Reproduced**, safe |
| Record sequence collision under concurrent creates | `create_target`, `platform_record_sequences` trigger | each insert computes `last_sequence+1` inside its statement; trigger advances max | reference sequence trigger | **Reproduced**, safe |
| Team last-owner write skew | `teams/memberships.rs:661-699` | owner check is inside the same DELETE/UPDATE; serialized D1 writer | explicit team `forUpdate` transaction + count after | **Equivalent under D1**, safe; see §8 |
| Two owners demoted/deleted concurrently | same | serialized: the second sees no other owner and is refused | same outcome with team lock | **Reproduced**, safe |
| Console two-team creation race | `teams.rs:229-275` | `NOT EXISTS team` in the insert; one wins | single organization rule | **Reproduced**, safe |
| Membership accept double-click | `teams/memberships/invitation.rs:300-420` | `confirmed=0` + digest guard; second gets already-confirmed | claim/update | **Reproduced**, safe |
| Duplicate identity email across users | `native_oidc/store.rs:66-72`, `:476-566` | Current new-identity path checks in the writing statement; existing identity reuses the stored email; no post-write confirm | write-then-confirm, delete on foreign owner | **No current D1 race found**; schema gap remains (F-01/F-02) |
| Concurrent first OAuth sign-in for the same provider/sub | `native_oidc/store.rs:500-566` | `resolved` CTE + identity unique; second batch sees identity | drop new user on Duplicate | **Reproduced**, safe |
| Double identity insert for a different user same email | same | only the unique provider/uid blocks; email ownership is not a database constraint | `identityEmailTaken` + post-confirm | **Not reproduced as a schema invariant** (F-01) |
| Double send of a message plan | `messaging/dispatch.rs:90-135` | plan claim + revision CAS; recipients unique | queue claim | **Reproduced**, safe |
| Double push publication | `messaging/dispatch/mqtt.rs:145-200` | push ledger and publication unique; recipient update only `pending` | push ledger | **Reproduced**, safe |
| Double webhook fan-out | `0106_webhooks.sql` trigger + `webhooks/delivery.rs:162-184` | unique `(outbox,webhook)`; delivery lease | ledger/queue | **Reproduced**, at-least-once |
| Duplicate webhook send after crash | `webhooks/delivery.rs:418-510` | possible after 120 s lease/isolate pause; no idempotency header | queue at-least-once | **At-least-once**, expected but unfenced (F-11) |
| Duplicate VCS job when delivery ID is empty | `vcs.rs:4935-4960`; `0112_vcs.sql:122-124` | partial unique excludes empty IDs | provider delivery key | **Not reproduced** (F-13) |
| VCS installation delete replay | `vcs.rs:4735-4746` | no delivery claim; deletes all matching projects | provider-authoritative delete | **Not verified**, replay risk (F-14) |
| Storage single upload double-finalize | `storage/files/upload.rs:257-340` | unique file ID and object key; ready guarded by `state='uploading'` + object key | file row reservation | **Reproduced**, safe |
| Multipart chunk double-upload | `storage/files/multipart.rs:153-255` | lease + `ON CONFLICT` part + hash comparison; loser 409 | multipart lock | **Reproduced**, safe |
| Multipart finalize double-run | `storage/files/multipart.rs:299-475` | lock token + ready guard; second sees ready and returns model | finalize claim | **Reproduced**, safe |
| S3 replacement vs total/GC | `s3.rs:356-409` | row update is guarded; total/GC is a separate batch | Storage API trigger | **Not reproduced** (F-06) |
| Compute build claimed twice after lease expiry | `compute_builds.rs:92-263` | second worker can claim after 120 s; old finish fenced | queue/status claim | **Not reproduced** as a lease defect (F-05) |
| Two builds activate the same resource | `compute_builds.rs:267-310`; `activation.rs:100-190` | each finish has its own lease; last commit sets `active_deployment_id` | last activation wins | **Likely reproduced**, last-write |
| Transaction commit twice | `transactions/effects.rs:651-705` | status/expiry/operations/token guard; second batch no-ops | transaction status guard | **Reproduced**, safe |
| Transaction append vs commit | `transactions/operations.rs:326-359`; `effects.rs:651-705` | operations-count CAS on both; one retries | transaction lock | **Reproduced**, safe |
| Session refresh double-exchange | `sessions/refresh.rs:92-120` | lease nonce; second 409 | no lease in reference | **Stricter**, safe but see F-03 |
| Session non-provider double-renew | `sessions.rs:291-357` | one 200, one 404 | last write, both 200 | **Not reproduced** (F-04) |
| Notification double-read | `notifications.rs:250-259` | boolean update by ID; idempotent | document update | **Reproduced** (no issue) |
| Worker cursor under overlapping Cron | `workers/stats.rs:134-138` | read-then-write, can regress | n/a | **Risk** (F-16/F-20) |
| Cross-tenant lost update | All tenant tables | Every write predicate includes `project_id`; global tables are deliberate (outbox, event log, GC, worker jobs, build objects) | project-scoped DBs | **No cross-tenant lost update found**; global ID/hostname constraints remain a hardening concern |

### 5.1 Cross-tenant analysis

No reviewed write path allows a tenant to update another tenant's row through a missing `project_id` predicate. The composite keys (`project_id` first), the `GRANTED`/`project::console_proof` checks and every cascade statement include the tenant. Deliberately global rows are `platform_outbox`, `platform_event_log`, `platform_storage_gc`, `platform_compute_build_objects`, `platform_worker_jobs` and `platform_proxy_rules`/`platform_proxy_hostnames` (domain routing). The last group uses globally unique domains and a reservation trigger (`0037_proxy_hostname_ownership.sql`), so two projects racing for one custom hostname get one winner; the domain is a global namespace by design.

The residual cross-tenant risks are **global constraints**, not row-level races: `platform_proxy_rules.id` is globally unique (`0035_proxy_rules.sql:4`), so a tenant-chosen rule ID can collide across projects; `platform_storage_buckets.generation` and `platform_storage_files.object_key` are globally unique but random; and VCS `InstallationDeleted` fan-out deletes installations for every project sharing a provider installation ID (`vcs.rs:4735-4746`). The first should be mapped to a 409 (the current `ON CONFLICT DO NOTHING` path does re-read the domain but an ID-only collision needs a clear error); the VCS case is provider-authoritative but should be delivery-claimed (F-14).

---

## 6. Method, assumptions and follow-up

- **Static only.** No D1, R2, Queue, Durable Object or provider call was made. The line references are from the current tree at this snapshot; later edits can shift them.
- **D1 assumptions.** The audit assumes `db.batch` is atomic and D1 has one writer. Both are Cloudflare D1 documented properties, but they were not exercised here. If the deployment ever enables D1 read replication via the Sessions API, the `changes()` chains, statement-level owner checks and immediate read-after-write assumptions in this document must be re-reviewed.
- **Reference comparison.** The PHP tree is the behavioural reference. Where a race is handled differently (identity email, session renewal, mail retry), the finding states the difference. Where the reference has no equivalent (S3 gateway, native D1 build lease), the finding says so rather than claiming parity.
- **Highest-value runtime checks.** (1) Concurrent OAuth provider linking with a shared provider email; (2) two concurrent non-provider session renewals; (3) a build intentionally exceeding 120 s; (4) an S3 PUT whose second batch is forced to fail; (5) a 100-operation transaction with relationships/nested documents; (6) a VCS receipt whose installation write is forced to fail; (7) the mail claim/crash sequence. Each can be run against a disposable D1 database with fault injection at the batch boundary.
- **No code or configuration changed.** Only this document was created.

---

## 7. Top 20 risks

| Rank | Risk | Finding | Severity | Current mitigation | Residual exposure |
|---:|---|---|---|---|---|
| 1 | Identity-email ownership is not a schema invariant; a duplicate link can make OAuth resolution choose the wrong user | F-01 | Medium | In-statement pre-checks on current writers; D1 serializes them | Legacy/import/future-writer duplicate; latent identity confusion |
| 2 | The same identity-email check is duplicated in seven writers | F-02 | Medium | Seven call-site checks | Any future/importer path that forgets the check |
| 3 | OAuth refresh token rotated at provider before the D1 CAS; CAS/D1 failure loses the new token | F-03 | Medium | 30 s lease, CAS, conflict response | Forced re-authentication; permanent for one-use rotation |
| 4 | Concurrent non-provider session renewal returns 404 | F-04 | Medium | CAS prevents lost update | Spurious sign-out / client error |
| 5 | Compute build lease expires after 120 s with no heartbeat | F-05 | Medium | Finish is fenced by lease | Duplicate builds, duplicate R2 work, false failed deployment after 5 attempts |
| 6 | S3 replacement updates file, bucket total and GC ledger in separate transactions | F-06 | Medium | Row update guarded; GC eventually | Wrong `totalSize`, leaked old objects, retry double-adjust |
| 7 | Transaction commit is one unbounded D1 batch | F-07 | Medium (conditional) | Finalization token; 4 retries | Large valid transaction cannot commit; repeated failure until expiry |
| 8 | VCS receipt consumed before installation/outbox write | F-08 | Medium | One-time receipt claim | Transient failure permanently burns the callback |
| 9 | Team invitation mail `uncertain` is terminal | F-09 | Medium | At-most-once state machine | Invitation silently lost after a crash |
| 10 | Email token/MFA mail `uncertain` is terminal | F-10 | Low | At-most-once | Lost OTP/magic link; user retries |
| 11 | Webhook completion is not fenced by a claim token | F-11 | Low | 120 s lease, 15 s HTTP timeout | Stale worker can overwrite a newer attempt; duplicate send |
| 12 | Webhook update/rotate is last-write-wins and can return an unstored secret | F-12 | Low | None | Lost admin changes; receiver signature failures |
| 13 | Empty VCS delivery IDs bypass the job unique index | F-13 | Low | `INSERT OR IGNORE` when ID present | Duplicate jobs/builds when a consumer exists |
| 14 | VCS installation-deleted replay has no delivery claim | F-14 | Low | Provider signature only | Reconnected installation removed by old event |
| 15 | Notification read permission check is outside the update | F-15 | Low | Stored permissions immutable in current API | Read-after-revocation; boolean last-write |
| 16 | Worker stats cursor can regress under overlapping Cron | F-16 | Low | Gauge newest-value guard | Repeated pages / duplicate work |
| 17 | `changes()` chaining across batch statements is implicit | F-17 | Low | Existing batch atomicity | Missing outbox/audit/job after a future edit; hard to test |
| 18 | Filtered bulk update/delete is last-write-wins without a row precondition | F-18 | Low | Batch selection is consistent | Newer single-row update can be overwritten |
| 19 | No generic idempotency key | F-19 | Low | Natural IDs, `x-appwrite-id`, transaction token | Duplicate resource on client retry |
| 20 | Overlapping Cron invocations are not single-flight | F-20 | Low | Idempotent sweeps, interval map | Duplicate scans/mail/proxy/build wakes |

Severity count: **0 High, 9 Medium, 11 Low**.

---

## 8. No issue found / verified safe

These areas were checked and no defect was found under the D1 single-writer/batch model. “Reference” indicates whether the reference behaviour is reproduced.

| Area | What was checked | Result | Reference |
|---|---|---|---|
| Account signup / email uniqueness | `account/users/create.rs:175-206`, `account/authenticate.rs:329-365`, `platform_users_email` unique index | A single statement checks the identity view and inserts; the unique `(project,email)` index catches the remaining user-email case. The second signup gets 409, not a duplicate. Email is lower-cased by `utopia_emails::Email::new` before storage. | Reproduced |
| Phone login / phone uniqueness | `account/phone.rs:202-250`; `platform_users_phone` expression unique index | `NOT EXISTS` and the unique index prevent a second phone owner; loser gets the phone-already-exists error. | Reproduced |
| Concurrent first OAuth sign-in (same provider/sub) | `native_oidc/store.rs:500-566` | `resolved` is evaluated in the same statement as the user insert; one batch wins, the other sees the identity and retries as an existing account. No ghost user was found under D1 serialization. | Reproduced |
| Team last owner removal/demotion | `teams/memberships.rs:661-699`; reference `Memberships/Delete.php:89-125`, `Update.php:101-135` | The owner check is inside the same `DELETE`/`UPDATE`, so a serialized second writer sees the first removal and is refused. Semantically equivalent to the reference's team `forUpdate` lock. | Reproduced (D1); see hardening note below |
| Console single organization creation | `teams.rs:229-275` | `NOT EXISTS (SELECT 1 FROM platform_teams WHERE project_id=p.id)` in the insert; one winner. | Reproduced |
| Membership invitation accept | `teams/memberships/invitation.rs:300-420` | `confirmed=0` + digest guard + marker; second accept returns already-confirmed. | Reproduced |
| Record create/update/upsert/delete | `records/writes.rs:736-841`, `records/writes/upsert.rs:13-124` | Previous-response + mutation-token CAS; insert `ON CONFLICT`; unique collision check inside the writing statement; outbox gated by the token. | Reproduced |
| Record bulk create/upsert | `records/writes/bulk.rs:438-580` | `snapshot_matches` rejects stale snapshots; duplicate IDs within the batch rejected; unique existing/staged checks; final staging rows deleted in the same batch. | Reproduced |
| Record sequence allocation | `create_target`, `platform_record_sequences` triggers, `transactions/effects.rs:772-799` | `last_sequence+1` is computed in the inserting statement; the trigger advances the high-water mark; transaction replay uses `last_sequence + row_number()`; no duplicate sequence under concurrent creates. | Reproduced |
| Record cascade/delete guards | `records/writes/deletes.rs:249-448`, `cascade.rs` | Restrict/cascade checks run inside the same batch; peer detach/delete statements share the primary guard; a failed statement aborts the batch. | Reproduced |
| Storage single upload | `storage/files/upload.rs:257-340` | `platform_storage_files` PK + object-key uniqueness; ready requires `state='uploading'`, matching object key and unexpired reservation; failure abandons and queues GC. | Reproduced |
| Storage multipart | `storage/files/multipart.rs:71-497` | One lock holder at a time, 120 s lease, part PK + hash check, ready requires lock and complete parts; second finalizer sees ready or 409. | Reproduced |
| Storage bucket totals | `0013_storage.sql:40-70` | `platform_storage_file_ready` increments and `platform_storage_file_cleanup` decrements in the same row statement; `max(0, ...)` prevents negative totals. | Reproduced |
| Messaging delivery plan | `messaging/dispatch.rs:104-135`, `recipients.rs:135-372` | Plan insert `DO NOTHING`, message transition only when `changes()=1`, page cursor CAS on `revision`, recipient unique `delivery_key`; a losing worker's staged rows are gated by `CURRENT`. | Reproduced |
| Messaging push ledger | `messaging/dispatch/mqtt.rs:145-215` | Push ledger/publication unique keys, recipient update only `mqtt_state='pending'`; repeated `record` calls do not double-publish. | Reproduced |
| Webhook fan-out | `0106_webhooks.sql`, `webhooks/delivery.rs:162-184` | One delivery row per `(outbox,webhook)`; claim serialization; no request-path drain (the scheduler calls `drain` at `events.rs:54`). | Reproduced |
| VCS state/receipt claims and job dedupe | `vcs.rs:1851-1861`, `:4935-4960`; `0112_vcs.sql:70-124` | `INSERT ... ON CONFLICT DO NOTHING` gives one winner for a state/receipt; jobs dedupe when delivery ID is present. | Reproduced for non-empty IDs |
| Compute source uploads | `project/compute/uploads.rs:45-320` | Part PK + `ON CONFLICT DO NOTHING`, hash check, `received` trigger, intent unique, sequence allocation inside the batch; duplicate part is accepted only for the same hash. | Reproduced |
| Compute deployment sequence | `project/compute/sequence.rs`, `duplicates.rs:180-260` | Sequence UPSERT and `CURRENT` select in one batch; owner guard includes resource revision and non-existence of the new deployment ID. | Reproduced |
| Compute build finish | `compute_builds.rs:187-263` | Every publication/activation/outbox/delete statement is gated by the lease; an old worker cannot finalize after a new claim. | Reproduced as a finish fence (lease duration is F-05) |
| Transaction create/append/commit/rollback | `transactions.rs:225-320`, `operations.rs:170-390`, `effects.rs:408-741` | Draft copy + operations-count CAS; finalization token + status/expiry/operations guard; rollback cleanup gated by its token; replay statements gated by `COMMITTED`. | Reproduced |
| Notification read | `notifications.rs:223-264`, `:728-782` | The read flag update is idempotent; the tracking pixel verifies message/recipient/channel and target project sequence before update. | Reproduced (boolean last-write is harmless) |
| Session create/delete | `account/sessions.rs:215-430` | Session insert/delete are batched with audit; active-account checks are repeated in the delete target; max-session trigger deletes older rows in the same statement. | Reproduced |
| Session refresh lease | `account/sessions/refresh.rs:92-120` | A single 30 s nonce lease prevents two refreshes from exchanging the same one-use token concurrently. | Stricter than reference (see F-03/F-04 for the failure path) |
| Cross-tenant predicates | Every tenant table; `platform_projects` cascade | All reviewed writes and cascades include `project_id`; no cross-tenant row update found. | Reproduced |

**Hardening note on the last-owner guard.** The Rust guard is a statement-level check, not an explicit team row lock. It is correct on D1 because the writer is serialized: two concurrent owner removals cannot both observe the other owner. It would be a write-skew risk on an adapter with concurrent snapshot writers (for example a future Postgres/Mongo transaction backend), where both `DELETE` statements could read the same pre-state. If the port ever moves off D1’s single writer, add a real row lock/`SELECT ... FOR UPDATE` equivalent or a serialized per-team counter before relying on this guard.

---

*End of audit.*