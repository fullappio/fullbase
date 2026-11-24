-- A query entry keeps its filter. Its preview and commit selections occupy separate journal rows.
ALTER TABLE platform_transaction_operations
    ADD COLUMN resolution INTEGER NOT NULL DEFAULT 0 CHECK(resolution IN (0,1,2));
ALTER TABLE platform_transaction_operations ADD COLUMN queued_at_ms INTEGER;
ALTER TABLE platform_transaction_operations ADD COLUMN replaces_position INTEGER;

CREATE INDEX platform_transaction_replacement ON platform_transaction_operations
    (project_id,transaction_id,replaces_position) WHERE replaces_position IS NOT NULL;

CREATE TABLE platform_transaction_patches (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    patch TEXT NOT NULL CHECK(json_valid(patch) AND json_type(patch)='object'),
    PRIMARY KEY(project_id,transaction_id,position),
    FOREIGN KEY(project_id,transaction_id,position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;
