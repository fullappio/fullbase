ALTER TABLE platform_compute_resources ADD COLUMN request_timeout_seconds INTEGER NOT NULL DEFAULT 30
    CHECK (request_timeout_seconds > 0);

CREATE TABLE platform_site_logs (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    site_sequence TEXT NOT NULL,
    resource_kind TEXT NOT NULL DEFAULT 'site' CHECK (resource_kind = 'site'),
    id TEXT NOT NULL,
    source_order INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    UNIQUE (project_id, id),
    FOREIGN KEY (project_id, resource_kind, site_id, site_sequence)
        REFERENCES platform_compute_resources (project_id, kind, id, source_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_site_logs_by_site ON platform_site_logs (project_id, site_id, site_sequence, source_order DESC, id);
CREATE INDEX platform_site_logs_by_date ON platform_site_logs (created_at_ms, sequence);
