ALTER TABLE platform_messaging_messages ADD COLUMN dispatch_due_at_ms INTEGER;

UPDATE platform_messaging_messages SET dispatch_due_at_ms=scheduled_at_ms WHERE status='scheduled';

CREATE INDEX platform_messaging_messages_dispatch
    ON platform_messaging_messages (dispatch_due_at_ms,project_id,id)
    WHERE dispatch_due_at_ms IS NOT NULL;
