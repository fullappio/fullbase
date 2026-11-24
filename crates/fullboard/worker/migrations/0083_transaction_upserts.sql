ALTER TABLE platform_transaction_operations ADD COLUMN upsert INTEGER NOT NULL DEFAULT 0 CHECK(upsert IN (0,1));

CREATE TABLE platform_transaction_views (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    patch TEXT NOT NULL CHECK(json_valid(patch) AND json_type(patch)='object'),
    PRIMARY KEY(project_id,transaction_id,position),
    FOREIGN KEY(project_id,transaction_id,position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;
