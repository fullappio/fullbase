-- Access paths for the scheduled retention sweeps and their hot lookups.
--
-- The statements below are the bounded cleanup statements in the Cron matrix
-- (`events.rs`) that had no usable index, so each run scanned its whole table
-- (or a full covering index) and built a temporary B-tree for the candidates.
-- The indexes are named after the statement that uses them and none replaces an
-- existing one:
--
--   * `workers/deletes.rs::sessions`, `workers/maintenance.rs::refresh_nonces`
--     and `workers/database.rs::transactions` sweep by `expires_at_ms`;
--     `0087`'s `platform_transaction_expired_batches` is partial on
--     `operation_batch_token IS NOT NULL` and cannot serve the transaction
--     sweep.
--   * `workers/deletes.rs::file_tokens` sweeps by `expires_at_ms`, partial
--     because a token without an expiry is never selected.
--   * `workers/maintenance.rs::usage_events` sweeps by `time_ms`.
--   * `workers/maintenance.rs::delivery_plans` sweeps the terminal plans by
--     `touched_at_ms`; `0071`'s resume index covers the non-terminal phases.
--   * `workers/deletes.rs::deployments` and `canceled_uploads` select by
--     deployment status and creation order.
--   * `notifications.rs::track` looks a notification up by message recipient;
--     the existing `platform_notifications_tracking` index is partial on
--     `message_id <> ''`, which the lookup does not carry as a predicate.
--
-- The worker-cron migration already adds
-- `platform_outbox_delivered (dispatched_at, id)` for the outbox sweep, and
-- `platform_event_log` is deleted by the same ids through its `outbox_id`
-- primary key, so no outbox index is repeated here.
-- `platform_webhook_deliveries` already has
-- `platform_webhook_deliveries_retention (status, created_at_ms)` and both
-- prune statements use it, so no index is added for it. `platform_worker_jobs`
-- holds one row per scheduled task, is read without a filter and has no
-- cleanup, so it keeps its primary key only.

CREATE INDEX IF NOT EXISTS platform_sessions_expiry
    ON platform_sessions (expires_at_ms);

CREATE INDEX IF NOT EXISTS platform_file_tokens_expiry
    ON platform_file_tokens (expires_at_ms)
    WHERE expires_at_ms IS NOT NULL;

CREATE INDEX IF NOT EXISTS platform_session_refresh_expiry
    ON platform_session_refresh (expires_at_ms);

CREATE INDEX IF NOT EXISTS platform_transactions_expiry
    ON platform_transactions (expires_at_ms);

CREATE INDEX IF NOT EXISTS platform_usage_events_retention
    ON platform_usage_events (time_ms);

CREATE INDEX IF NOT EXISTS platform_messaging_delivery_plans_retention
    ON platform_messaging_delivery_plans (touched_at_ms)
    WHERE phase IN ('ready', 'failed');

CREATE INDEX IF NOT EXISTS platform_compute_deployments_cleanup
    ON platform_compute_deployments (status, created_at_ms, id);

CREATE INDEX IF NOT EXISTS platform_notifications_track
    ON platform_notifications (message_id, channel, recipient_hash, target_project_id, sequence);