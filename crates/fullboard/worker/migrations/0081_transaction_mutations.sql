CREATE TABLE platform_transaction_baselines (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    response TEXT NOT NULL CHECK(json_valid(response) AND json_type(response)='object'),
    mutation_token TEXT,
    PRIMARY KEY(project_id,transaction_id,position),
    FOREIGN KEY(project_id,transaction_id,position)
      REFERENCES platform_transaction_operations(project_id,transaction_id,position) ON DELETE CASCADE
) STRICT;

ALTER TABLE platform_transaction_operations ADD COLUMN deleted_sequence TEXT;
ALTER TABLE platform_outbox ADD COLUMN transaction_token TEXT;
ALTER TABLE platform_outbox ADD COLUMN transaction_position INTEGER;
CREATE INDEX platform_outbox_transaction ON platform_outbox (project_id,transaction_token,transaction_position)
    WHERE transaction_token IS NOT NULL;
