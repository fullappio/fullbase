ALTER TABLE platform_record_create_batch RENAME TO platform_record_batch;

CREATE INDEX platform_record_batch_ids ON platform_record_batch (token, id);
