-- Evaluated inputs belong to the private commit draft. The original journal
-- retains the submitted values for pending reads and commit retries.
CREATE TABLE platform_transaction_upsert_resolved_inputs (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    operation_position INTEGER NOT NULL,
    ordinal INTEGER NOT NULL CHECK(ordinal>0),
    payload TEXT NOT NULL CHECK(json_valid(payload) AND json_type(payload)='object'),
    force_write INTEGER NOT NULL CHECK(force_write IN (0,1)),
    validation_error TEXT,
    PRIMARY KEY(project_id,transaction_id,operation_position,ordinal),
    FOREIGN KEY(project_id,transaction_id,operation_position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;
