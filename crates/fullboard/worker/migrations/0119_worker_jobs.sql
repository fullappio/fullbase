-- Durable bookkeeping for the Cron task matrix in `events.rs`.
--
-- One row per scheduled task: when it last started and finished, how much it
-- reported, and the last failure. The scheduler reads the table once per Cron
-- to skip tasks whose interval has not elapsed, then writes the outcome of
-- every run. A task that keeps failing stays visible here instead of only in
-- Worker logs, and a bounded multi-run sweep (resource gauges) resumes from
-- `cursor` where the previous run stopped.
--
-- The table holds one row per task and is never pruned.

CREATE TABLE platform_worker_jobs (
    name TEXT PRIMARY KEY NOT NULL,
    last_started_ms INTEGER NOT NULL,
    last_finished_ms INTEGER NOT NULL,
    last_success_ms INTEGER,
    runs INTEGER NOT NULL DEFAULT 0 CHECK (runs >= 0),
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    observed INTEGER NOT NULL DEFAULT 0 CHECK (observed >= 0),
    cursor TEXT NOT NULL DEFAULT '',
    last_error TEXT
) STRICT;