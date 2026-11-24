-- The filtered bulk update/delete path now snapshots each selected row before
-- it stages the write, so it can prove the row did not change between the
-- snapshot read and the write batch. Single-row updates already use the same
-- previous-response + mutation-token guard.
ALTER TABLE platform_record_batch ADD COLUMN previous TEXT;
ALTER TABLE platform_record_batch ADD COLUMN previous_token TEXT;

CREATE INDEX platform_record_batch_previous ON platform_record_batch (token, id, previous_token);