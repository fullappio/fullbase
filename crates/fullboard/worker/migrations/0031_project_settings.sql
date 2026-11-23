ALTER TABLE platform_projects ADD COLUMN project_metadata TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(project_metadata) AND json_type(project_metadata) = 'object');

CREATE INDEX platform_sessions_creation ON platform_sessions (project_id, created_at_ms);

CREATE TABLE platform_passkeys (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    verified INTEGER NOT NULL CHECK (verified IN (0,1)),
    created_at_ms INTEGER NOT NULL,
    document TEXT NOT NULL CHECK (json_valid(document) AND json_type(document) = 'object'),
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_passkeys_owner ON platform_passkeys (project_id, user_id);
CREATE INDEX platform_passkeys_verification ON platform_passkeys (project_id, verified, created_at_ms);
