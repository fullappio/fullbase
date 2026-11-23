CREATE TABLE platform_database_catalog (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('legacy', 'tablesdb', 'documentsdb', 'vectorsdb')),
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id)
) STRICT;
