CREATE TABLE platform_transaction_upsert_specs (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    definition TEXT NOT NULL CHECK(json_valid(definition) AND json_type(definition)='object'),
    validation_error TEXT,
    PRIMARY KEY(project_id,transaction_id,position),
    FOREIGN KEY(project_id,transaction_id,position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;
