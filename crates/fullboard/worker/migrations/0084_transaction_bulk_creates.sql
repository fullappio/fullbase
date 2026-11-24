ALTER TABLE platform_transaction_operations
    ADD COLUMN operation_index INTEGER CHECK(operation_index > 0);

ALTER TABLE platform_transaction_operations
    ADD COLUMN bulk_create INTEGER NOT NULL DEFAULT 0 CHECK(bulk_create IN (0,1));

ALTER TABLE platform_transaction_views
    ADD COLUMN merge_committed INTEGER NOT NULL DEFAULT 1 CHECK(merge_committed IN (0,1));

CREATE INDEX platform_transaction_operation_order ON platform_transaction_operations
    (project_id,transaction_id,coalesce(operation_index,position),position);
