ALTER TABLE platform_collection_catalog ADD COLUMN schema_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE platform_collection_schema ADD COLUMN mutation_token TEXT;

CREATE TABLE platform_schema_jobs (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('attribute', 'index')),
    key TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('create', 'delete')),
    tables INTEGER NOT NULL CHECK (tables IN (0, 1)),
    queued_at TEXT NOT NULL,
    FOREIGN KEY (project_id, database_id, collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_schema_jobs_order ON platform_schema_jobs (queued_at, id);

CREATE TRIGGER platform_schema_revision_insert AFTER INSERT ON platform_collection_schema
BEGIN
    UPDATE platform_collection_catalog SET schema_revision = schema_revision + 1
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id AND id = NEW.collection_id;
END;

CREATE TRIGGER platform_schema_revision_update AFTER UPDATE ON platform_collection_schema
BEGIN
    UPDATE platform_collection_catalog SET schema_revision = schema_revision + 1
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id AND id = NEW.collection_id;
END;

CREATE TRIGGER platform_schema_revision_delete AFTER DELETE ON platform_collection_schema
BEGIN
    UPDATE platform_collection_catalog SET schema_revision = schema_revision + 1
    WHERE project_id = OLD.project_id AND database_id = OLD.database_id AND id = OLD.collection_id;
END;
