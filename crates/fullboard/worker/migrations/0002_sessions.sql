ALTER TABLE platform_projects ADD COLUMN account_enabled INTEGER NOT NULL DEFAULT 1 CHECK (account_enabled IN (0, 1));
ALTER TABLE platform_projects ADD COLUMN sessions_invalidated_at_ms INTEGER;

CREATE TABLE platform_users (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    password_reset_required INTEGER NOT NULL CHECK (password_reset_required IN (0, 1)),
    minimum_factors INTEGER NOT NULL CHECK (minimum_factors IN (1, 2)),
    prefs TEXT NOT NULL CHECK (json_valid(prefs) AND json_type(prefs) = 'object'),
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE TABLE platform_sessions (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    secret_digest TEXT NOT NULL CHECK (length(secret_digest) = 64),
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    factors INTEGER NOT NULL CHECK (factors >= 0),
    PRIMARY KEY (project_id, user_id, id),
    UNIQUE (project_id, user_id, secret_digest),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;
