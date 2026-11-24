ALTER TABLE platform_transaction_operations
    ADD COLUMN bulk_upsert INTEGER NOT NULL DEFAULT 0 CHECK(bulk_upsert IN (0,1));

CREATE TABLE platform_transaction_upsert_inputs (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    operation_position INTEGER NOT NULL,
    ordinal INTEGER NOT NULL CHECK(ordinal > 0),
    record_id TEXT NOT NULL,
    payload TEXT NOT NULL CHECK(json_valid(payload) AND json_type(payload)='object'),
    validation_error TEXT,
    PRIMARY KEY(project_id,transaction_id,operation_position,ordinal),
    FOREIGN KEY(project_id,transaction_id,operation_position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;
