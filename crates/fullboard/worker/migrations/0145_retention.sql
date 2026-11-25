-- Access paths for the consolidated retention matrix (`retention.rs`, called by
-- `workers/maintenance.rs` from the Cron matrix in `events.rs`).
--
-- The migration adds indexes only: no column, no foreign key and no trigger.
-- Retention never deletes a project row and never adds a reference that could
-- block a project cascade.
--
-- Already indexed by an earlier migration (not repeated here):
--
--   * sessions, refresh nonces, file tokens: `0135_cleanup_indexes.sql`
--   * account tokens, MFA/passkey challenges and tokens, OAuth2 flows/proofs,
--     VCS PKCE/state locks: the migration that created each table
--   * delivered outbox rows: `platform_outbox_delivered` (`0137_worker_cron.sql`)
--   * delivery plans: `platform_messaging_delivery_plans_retention` (`0135`)
--     and the resume index (`0071`)
--   * webhook deliveries: `platform_webhook_deliveries_retention` (`0106`)
--   * usage events: `platform_usage_events_retention` (`0135`)
--   * site logs and function executions: `platform_site_logs_by_date`,
--     `platform_function_executions_by_date`
--   * terminal deployments: `platform_compute_deployments_cleanup` (`0135`)
--   * terminal VCS jobs: `platform_vcs_jobs_terminal` (`0112`)
--   * team invite mail: `platform_team_mail_pending (state, attempt_at_ms)`
--   * build intent leases: `platform_compute_build_intents_due` (`0053`)

-- The outbox split keeps audit rows for a longer window than realtime events.
-- The partial index covers only audit rows that are already dispatched, which
-- are the only ones a retention sweep can select; the existing delivered index
-- keeps serving the event window.
CREATE INDEX IF NOT EXISTS platform_outbox_audit
    ON platform_outbox (dispatched_at, id)
    WHERE audit_event <> '' AND dispatched_at IS NOT NULL;

-- A terminal message is selected by status and `updated_at`. The partial index
-- excludes draft, scheduled and processing rows, which the sweep never touches.
CREATE INDEX IF NOT EXISTS platform_messaging_messages_retention
    ON platform_messaging_messages (status, updated_at)
    WHERE status IN ('sent', 'failed');

-- A message is kept while a schedule can still fire it; the guard is a lookup
-- by the message identity, not a scan of every schedule.
CREATE INDEX IF NOT EXISTS platform_schedules_message
    ON platform_schedules (project_id, resource_id)
    WHERE resource_type = 'message';

-- Notifications expire by age, and a notification whose target project is gone
-- is removed after a short grace even when the row is newer than the channel
-- window.
CREATE INDEX IF NOT EXISTS platform_notifications_retention
    ON platform_notifications (created_at, sequence);

CREATE INDEX IF NOT EXISTS platform_notifications_target
    ON platform_notifications (target_project_id)
    WHERE target_project_id <> '';

-- A transfer carries a sealed secret and is useless after its expiry.
CREATE INDEX IF NOT EXISTS platform_project_transfers_expiry
    ON platform_project_transfers (expires_at_ms);

-- Migration jobs keep source/destination coordinates until a terminal status
-- ages out; a live claim keeps the row past the window.
CREATE INDEX IF NOT EXISTS platform_migrations_retention
    ON platform_migrations (status, updated_at)
    WHERE status IN ('failed', 'completed');

-- A signed-out device keeps its credential but not the client IP and user agent
-- that signed it in (`docs/privacy.md` P-13).
CREATE INDEX IF NOT EXISTS platform_auth_devices_anonymous
    ON platform_auth_devices (updated_at_ms)
    WHERE active_user_id IS NULL AND client_metadata <> '{}';