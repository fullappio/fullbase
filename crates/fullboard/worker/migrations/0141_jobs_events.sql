-- Durable inbox for jobs-service callbacks (`POST /v1/jobs/event`).
--
-- The jobs service delivers signed CloudEvents at-least-once and retries any
-- non-2xx, so every verified event is written here before it is applied. The
-- event id is the CloudEvent id, unique per project: a redelivery conflicts
-- and is acknowledged without a second application. A row that cannot be
-- applied yet stays `pending` for the bounded replay pass; one that errored
-- becomes `failed` and is retried until `attempts` reaches the consumer's
-- limit, then it is left for the retention sweep.
--
-- `target_kind` / `target_id` name the row the event addresses (a deployment
-- or a function execution). Unknown types are stored with `unknown` and the
-- reason `unknown_type` so a future event stays visible without failing the
-- delivery loop. Terminal rows are pruned by age in bounded batches.

CREATE TABLE platform_jobs_events (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL CHECK (id <> ''),
    type TEXT NOT NULL CHECK (type <> ''),
    target_kind TEXT NOT NULL CHECK (target_kind IN ('deployment', 'execution', 'unknown')),
    target_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('pending', 'applied', 'ignored', 'failed')),
    reason TEXT NOT NULL DEFAULT '',
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    received_at_ms INTEGER NOT NULL,
    applied_at_ms INTEGER,
    PRIMARY KEY (project_id, id)
) STRICT;

-- Bounded replay: oldest unfinished events first.
CREATE INDEX platform_jobs_events_pending ON platform_jobs_events (received_at_ms)
WHERE status IN ('pending', 'failed');

-- Bounded retention: oldest terminal events first.
CREATE INDEX platform_jobs_events_retention ON platform_jobs_events (received_at_ms)
WHERE status IN ('applied', 'ignored', 'failed');

-- The ready join reads an event's application back from this table.
CREATE INDEX platform_jobs_events_target ON platform_jobs_events (project_id, target_id, type, status);