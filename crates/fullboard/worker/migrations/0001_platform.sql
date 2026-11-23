CREATE TABLE platform_projects (
    id TEXT PRIMARY KEY NOT NULL,
    rest_enabled INTEGER NOT NULL DEFAULT 1 CHECK (rest_enabled IN (0, 1)),
    locale_enabled INTEGER NOT NULL DEFAULT 1 CHECK (locale_enabled IN (0, 1))
) STRICT;

INSERT INTO platform_projects (id) VALUES ('console');

CREATE TABLE platform_project_keys (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    secret_digest TEXT NOT NULL CHECK (length(secret_digest) = 64),
    scopes TEXT NOT NULL CHECK (json_valid(scopes) AND json_type(scopes) = 'array'),
    expires_at_ms INTEGER,
    PRIMARY KEY (project_id, secret_digest)
) STRICT;
