-- Migrations API jobs. One row per `POST /v1/migrations/*`, scoped to the project that owns it.
-- The public model is stored whole in `response`; the leading columns exist only for strict ordering
-- and for the filters the reference allows. Credentials are never stored: a provider job records the
-- provider error instead of a secret, and file transfers keep only their storage coordinates.

CREATE TABLE platform_migrations (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    status TEXT NOT NULL CHECK (status IN ('pending', 'processing', 'failed', 'completed')),
    stage TEXT NOT NULL,
    source TEXT NOT NULL,
    destination TEXT NOT NULL DEFAULT '',
    resource_id TEXT NOT NULL DEFAULT '',
    parent_resource_id TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    -- A claimed job is owned by one scheduler run until this deadline. A crashed
    -- run leaves the deadline in the past and the next Cron reclaims the job.
    claim_token TEXT,
    claim_until_ms INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Stable for the life of the job, so a replay after a lost acknowledgement
    -- addresses the same rows/objects instead of creating a second copy.
    idempotency_key TEXT NOT NULL,
    processed INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence),
    UNIQUE (project_id, idempotency_key)
) STRICT;

CREATE INDEX platform_migrations_created ON platform_migrations (project_id, created_at, id);
CREATE INDEX platform_migrations_status ON platform_migrations (project_id, status);
CREATE INDEX platform_migrations_stage ON platform_migrations (project_id, stage);
CREATE INDEX platform_migrations_source ON platform_migrations (project_id, source);
CREATE INDEX platform_migrations_resource ON platform_migrations (project_id, resource_id);
CREATE INDEX platform_migrations_parent_resource ON platform_migrations (project_id, parent_resource_id);