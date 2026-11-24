CREATE TABLE platform_record_operator_runs (
    token TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    expires_at_ms INTEGER NOT NULL,
    verified INTEGER NOT NULL DEFAULT 0 CHECK(verified IN (0,1))
) STRICT;

CREATE INDEX platform_record_operator_expiry ON platform_record_operator_runs(expires_at_ms);

CREATE TABLE platform_record_operator_rows (
    token TEXT NOT NULL REFERENCES platform_record_operator_runs(token) ON DELETE CASCADE,
    phase INTEGER NOT NULL CHECK(phase IN (0,1)),
    position INTEGER NOT NULL CHECK(position>=0),
    id TEXT NOT NULL,
    response TEXT NOT NULL CHECK(json_valid(response) AND json_type(response)='object'),
    mutation_token TEXT,
    PRIMARY KEY(token,phase,position)
) STRICT;
