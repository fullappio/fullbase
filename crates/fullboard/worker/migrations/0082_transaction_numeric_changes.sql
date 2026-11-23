ALTER TABLE platform_transaction_operations ADD COLUMN preview_patch TEXT
    CHECK(preview_patch IS NULL OR (json_valid(preview_patch) AND json_type(preview_patch)='object'));
ALTER TABLE platform_transaction_operations ADD COLUMN numeric_error TEXT
    CHECK(numeric_error IS NULL OR json_valid(numeric_error));
ALTER TABLE platform_transaction_operations ADD COLUMN skip_write INTEGER NOT NULL DEFAULT 0 CHECK(skip_write IN (0,1));
