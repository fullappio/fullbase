CREATE TABLE platform_function_executions (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    function_id TEXT NOT NULL,
    function_sequence TEXT NOT NULL,
    resource_kind TEXT NOT NULL DEFAULT 'function' CHECK (resource_kind = 'function'),
    id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    source_order INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    UNIQUE (project_id, id),
    FOREIGN KEY (project_id, resource_kind, function_id, function_sequence)
        REFERENCES platform_compute_resources (project_id, kind, id, source_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_function_executions_by_function
    ON platform_function_executions (project_id, function_id, function_sequence, source_order DESC, id);
CREATE INDEX platform_function_executions_by_date
    ON platform_function_executions (created_at_ms, sequence);
