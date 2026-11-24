-- Single-flight lease, cursor revision and the outbox retention index for the
-- Cron task matrix.
--
-- `platform_worker_jobs` already records one row per scheduled task. The matrix
-- itself uses a reserved `cron.matrix` row: `lease_token` names the invocation
-- that owns the matrix and `lease_until_ms` bounds the claim, so a second Cron
-- invocation skips the whole matrix instead of repeating its work. `revision`
-- fences cursor writes: a run may only advance `cursor` when the row still
-- carries the revision it read, so a delayed run cannot move a newer cursor
-- backwards.
--
-- The outbox retention sweep selects delivered rows by `dispatched_at` and
-- `id`; without an index that predicate scans the whole journal. The partial
-- index only covers delivered rows, so pending events keep their own smaller
-- index.

ALTER TABLE platform_worker_jobs ADD COLUMN lease_token TEXT;
ALTER TABLE platform_worker_jobs ADD COLUMN lease_until_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE platform_worker_jobs ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

CREATE INDEX platform_outbox_delivered ON platform_outbox (dispatched_at, id)
    WHERE dispatched_at IS NOT NULL;