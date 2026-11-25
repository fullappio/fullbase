-- Composite access paths for the hot list routes and the Cron sweeps.
--
-- `0140` covered the deployment listing by function/site. This migration
-- closes the statements that `EXPLAIN QUERY PLAN` still answered with
-- `SCAN <table>`: the migration claim, the notification producer cursor, the
-- project-deletion queue, the delivery-recovery sweeps, the passkey prune, the
-- proxy-hostname lease sweep, the console monitor lookup and the messaging
-- `ready` dispatch. It also adds the three missing child/FK indexes.
--
-- Each index is named after the statement that uses it. None replaces or
-- duplicates an existing access path; `sql-index-proof.mjs` compares every
-- signature against the indexes already defined by `0001`-`0141`.
--
-- The list routes that order by `coalesce(source_sequence, rowid)` (records,
-- files, users, file tokens, memberships, teams) keep a temporary B-tree for
-- the page: SQLite rejects `rowid` inside an index expression, so that cursor
-- sort cannot be indexed. Those statements still seek the project prefix; the
-- proof records them as `SEARCH`, never `SCAN`, and documents the sort.

-- The schema-job foreign key is `(project_id, database_id, collection_id)`.
-- Deleting a database or collection runs the FK cascade and
-- `catalog_writes.rs` deletes the pending jobs by project/database; without
-- this index both scanned every queued job on the platform. The trailing
-- columns also serve the fulltext job lookup in `0132_record_search_index.sql`.
CREATE INDEX IF NOT EXISTS platform_schema_jobs_collection
    ON platform_schema_jobs (project_id, database_id, collection_id, kind, key, action);

-- `GET /v1/account/sessions` and `GET /v1/users/:userId/sessions` order by
-- `created_at_ms, rowid`. `platform_sessions_creation (project_id, ...)` only
-- sought the project and then read every session of every user in it;
-- `platform_sessions_recency` is ordered `id DESC`, which does not match the
-- `rowid` tie-break. This index seeks the single user and returns the rows
-- already ordered (the implicit rowid suffix is the tie-break).
CREATE INDEX IF NOT EXISTS platform_sessions_user_created
    ON platform_sessions (project_id, user_id, created_at_ms);

-- `migrations/jobs.rs::claim_next` claims the oldest open job across every
-- project: `status='pending' OR (status='processing' AND claim_until_ms<=?)`,
-- ordered by `sequence`. The previous plan scanned the whole history and built
-- a temporary B-tree. The covering index touches only the two open states.
CREATE INDEX IF NOT EXISTS platform_migrations_claim
    ON platform_migrations (status, claim_until_ms, sequence);

-- `notifications/producer.rs::drain_alerts` walks alerts by an `(updated_at,
-- rowid)` cursor across every project. The ordered index serves both the range
-- and the order, so the producer never scans settled alert history.
CREATE INDEX IF NOT EXISTS platform_monitor_alerts_updated
    ON platform_monitor_alerts (updated_at);

-- `project/deletions.rs::advance_pending` polls `stage<>'done'` in
-- `updated_at` order. `platform_project_deletions_pending (stage,...)` cannot
-- serve the negation; the partial index contains only unfinished jobs.
CREATE INDEX IF NOT EXISTS platform_project_deletions_due
    ON platform_project_deletions (updated_at)
    WHERE stage <> 'done';

-- `account/email_tokens/delivery.rs` and `account/mfa/delivery.rs` move a
-- `sending` row whose attempt went silent to `uncertain`. Both statements
-- scanned their whole table every Cron tick; the partial indexes contain only
-- in-flight rows, which are the only candidates.
CREATE INDEX IF NOT EXISTS platform_account_tokens_recovery
    ON platform_account_tokens (delivery_attempt_at_ms)
    WHERE delivery_state = 'sending';

CREATE INDEX IF NOT EXISTS platform_mfa_challenges_recovery
    ON platform_mfa_challenges (delivery_attempt_at_ms)
    WHERE delivery_state = 'sending';

-- `account::prune_passkeys` deletes unverified passkeys by age.
-- `platform_passkeys_verification` starts with `project_id`, so the global
-- prune scanned its whole covering index and sorted; the partial index is
-- already in age order.
CREATE INDEX IF NOT EXISTS platform_passkeys_unverified
    ON platform_passkeys (created_at_ms)
    WHERE verified = 0;

-- `workers/certificates.rs` reclaims expired proxy-hostname leases and counts
-- the hostnames queued for provider deletion. Both are global sweeps over a
-- small queue, but neither had an access path and scanned every hostname.
CREATE INDEX IF NOT EXISTS platform_proxy_hostnames_lease
    ON platform_proxy_hostnames (lease_until_ms)
    WHERE lease_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS platform_proxy_hostnames_delete
    ON platform_proxy_hostnames (delete_requested, provider_id);

-- The console resolves a monitor by its random ID alone (`console/alerts.rs`),
-- so the project-leading primary key scans every monitor on the platform. The
-- `id` prefix makes that lookup a seek; `project_id` keeps the row addressing
-- project-scoped when two projects ever share a monitor ID.
CREATE INDEX IF NOT EXISTS platform_monitors_lookup
    ON platform_monitors (id, project_id);

-- The messaging dispatcher announces every `ready` plan whose message is still
-- `processing`, in `touched_at_ms` order. `platform_messaging_delivery_plans_
-- resume` is partial on the non-terminal phases and `_retention` is partial on
-- the terminal ones, so neither could serve this query; it scanned the plan
-- table every run. The phase-leading index seeks `ready` and returns the page
-- already ordered.
CREATE INDEX IF NOT EXISTS platform_messaging_delivery_plans_ready
    ON platform_messaging_delivery_plans (phase, touched_at_ms, project_id, message_id);

-- Two project children had no index on their cascade key, so deleting a
-- project scanned their whole table once per attempt (M-14, the same class as
-- `platform_schema_jobs`). Both rows belong to one project and are small, but
-- the scan is unbounded on a shared database.
CREATE INDEX IF NOT EXISTS platform_function_event_payloads_project
    ON platform_function_event_payloads (project_id);

CREATE INDEX IF NOT EXISTS platform_record_operator_runs_project
    ON platform_record_operator_runs (project_id);