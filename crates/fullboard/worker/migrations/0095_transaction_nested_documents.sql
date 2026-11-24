CREATE TABLE IF NOT EXISTS platform_transaction_nested_specs (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    operation_index INTEGER NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    schema_revision TEXT NOT NULL,
    definition TEXT NOT NULL CHECK(json_valid(definition) AND json_type(definition)='object'),
    PRIMARY KEY (project_id, transaction_id, position, ordinal),
    FOREIGN KEY (project_id, transaction_id, position)
      REFERENCES platform_transaction_operations (project_id, transaction_id, position) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS platform_transaction_nested_commit
    ON platform_transaction_nested_specs (project_id, transaction_id, operation_index);
