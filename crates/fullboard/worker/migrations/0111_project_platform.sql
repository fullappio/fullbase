-- Console-side project platform surfaces that live in the platform database:
-- project transfers and project schedules.

CREATE TABLE platform_project_transfers (
    id TEXT PRIMARY KEY NOT NULL,
    resource_type TEXT NOT NULL DEFAULT 'projects' CHECK (resource_type = 'projects'),
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    sender_team_id TEXT NOT NULL,
    sender_team_sequence TEXT NOT NULL,
    recipient_team_id TEXT NOT NULL DEFAULT '',
    recipient_team_sequence TEXT NOT NULL DEFAULT '',
    -- Secrets are sealed with the auth_secrets envelope. `secret` remains for
    -- a one-time backfill of rows written before sealing and is cleared as
    -- soon as they are opened.
    secret TEXT,
    sealed_secret TEXT,
    expires_at TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

CREATE INDEX platform_project_transfers_sender
    ON platform_project_transfers (sender_team_sequence, created_at);
CREATE INDEX platform_project_transfers_project
    ON platform_project_transfers (project_id);

CREATE TABLE platform_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    project_sequence TEXT NOT NULL DEFAULT '',
    resource_type TEXT NOT NULL CHECK (resource_type IN ('function', 'execution', 'message')),
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL DEFAULT '',
    resource_updated_at TEXT NOT NULL,
    schedule TEXT NOT NULL DEFAULT '',
    interval_minutes INTEGER NOT NULL DEFAULT 0 CHECK (interval_minutes >= 0),
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    data TEXT CHECK (data IS NULL OR json_valid(data)),
    region TEXT NOT NULL DEFAULT 'default',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

CREATE INDEX platform_schedules_project
    ON platform_schedules (project_id, created_at);

CREATE TABLE platform_video_profiles (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    codec TEXT NOT NULL DEFAULT 'h264',
    video_bit_rate INTEGER NOT NULL CHECK (video_bit_rate BETWEEN 32 AND 20000),
    audio_bit_rate INTEGER NOT NULL CHECK (audio_bit_rate BETWEEN 32 AND 512),
    width INTEGER NOT NULL CHECK (width BETWEEN 16 AND 4320),
    height INTEGER NOT NULL CHECK (height BETWEEN 16 AND 4320),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, width, height, video_bit_rate, audio_bit_rate, codec)
) STRICT;

CREATE INDEX platform_video_profiles_order
    ON platform_video_profiles (project_id, codec, height);
-- Durable, bounded project deletion. The project row is marked deleting and a
-- job drains tenant tables in fixed-size batches before the final cascade.
CREATE TABLE platform_project_deletions (
    project_id TEXT PRIMARY KEY NOT NULL,
    actor_id TEXT NOT NULL DEFAULT '',
    stage TEXT NOT NULL DEFAULT 'tenant' CHECK (stage IN ('tenant', 'project', 'done')),
    deleted_rows INTEGER NOT NULL DEFAULT 0 CHECK (deleted_rows >= 0),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
) STRICT;

CREATE INDEX platform_project_deletions_pending
    ON platform_project_deletions (stage, updated_at);
