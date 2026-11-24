CREATE TABLE IF NOT EXISTS platform_record_relations (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    parent_collection_id TEXT NOT NULL,
    parent_key TEXT NOT NULL,
    parent_id TEXT NOT NULL,
    child_collection_id TEXT NOT NULL,
    child_key TEXT NOT NULL,
    child_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, database_id, parent_collection_id, parent_key, parent_id,
                 child_collection_id, child_key, child_id)
);

CREATE INDEX IF NOT EXISTS platform_record_relations_child
    ON platform_record_relations (project_id, database_id, child_collection_id, child_key, child_id);
