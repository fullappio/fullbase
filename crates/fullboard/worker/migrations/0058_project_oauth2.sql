CREATE TABLE platform_project_oauth2 (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects(id) ON DELETE CASCADE,
    project_sequence TEXT NOT NULL,
    sealed_settings TEXT NOT NULL CHECK (json_valid(sealed_settings))
) STRICT;
