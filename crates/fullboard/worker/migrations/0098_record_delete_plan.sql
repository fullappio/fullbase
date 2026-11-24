-- Scratch closure for a cascade delete. Rows exist only while the immediate
-- batch, the commit batch, or a rollback is running; each of those paths
-- deletes them before it returns, including when the delete is refused.

CREATE TABLE IF NOT EXISTS platform_record_delete_plan (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    operation_index INTEGER NOT NULL,
    collection_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    depth INTEGER NOT NULL CHECK (depth >= 0),
    PRIMARY KEY (project_id, database_id, scope_id, operation_index, collection_id, record_id)
) STRICT;

CREATE INDEX IF NOT EXISTS platform_record_delete_plan_depth
    ON platform_record_delete_plan (project_id, scope_id, depth);
