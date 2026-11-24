ALTER TABLE platform_transactions ADD COLUMN operation_batch_token TEXT;

ALTER TABLE platform_transaction_operations
    ADD COLUMN preview_hidden INTEGER NOT NULL DEFAULT 0 CHECK(preview_hidden IN (0,1));

CREATE INDEX platform_transaction_expired_batches ON platform_transactions(expires_at_ms,project_id)
    WHERE operation_batch_token IS NOT NULL;
