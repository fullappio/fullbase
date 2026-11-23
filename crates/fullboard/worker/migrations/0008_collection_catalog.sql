CREATE TABLE platform_collection_catalog (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    id TEXT NOT NULL,
    source_sequence INTEGER,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, database_id, id),
    FOREIGN KEY (project_id, database_id)
        REFERENCES platform_database_catalog (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_collection_schema (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('attribute', 'index')),
    key TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    definition TEXT NOT NULL CHECK (json_valid(definition) AND json_type(definition) = 'object'),
    detail TEXT CHECK (json_valid(detail) AND json_type(detail) = 'object'),
    PRIMARY KEY (project_id, database_id, collection_id, kind, key),
    FOREIGN KEY (project_id, database_id, collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_collection_schema_order
    ON platform_collection_schema (project_id, database_id, collection_id, kind, position);

CREATE INDEX platform_collection_catalog_order
    ON platform_collection_catalog (project_id, database_id, source_sequence, id);
