ALTER TABLE platform_storage_buckets ADD COLUMN source_sequence TEXT;
ALTER TABLE platform_storage_files ADD COLUMN source_sequence TEXT;

CREATE TABLE platform_file_tokens (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    object_key TEXT CHECK (object_key IS NULL OR object_key <> '')
        REFERENCES platform_storage_files (object_key) ON DELETE SET NULL ON UPDATE SET NULL,
    resource_internal_id TEXT NOT NULL,
    issued_at INTEGER NOT NULL,
    expires_at_ms INTEGER,
    accessed_at_ms INTEGER,
    legacy INTEGER NOT NULL DEFAULT 0 CHECK (legacy IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 0,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE INDEX platform_file_tokens_by_object ON platform_file_tokens (object_key);
CREATE UNIQUE INDEX platform_file_tokens_legacy_ids ON platform_file_tokens (id) WHERE legacy = 1;

CREATE TRIGGER platform_file_token_created AFTER INSERT ON platform_file_tokens
WHEN NEW.legacy = 0
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'tokens.' || NEW.id || '.create', 'token.create', 'token/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_file_token_updated AFTER UPDATE OF revision ON platform_file_tokens
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'tokens.' || NEW.id || '.update', 'tokens.update', 'tokens/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_file_token_deleted AFTER DELETE ON platform_file_tokens
WHEN EXISTS (SELECT 1 FROM platform_projects WHERE id = OLD.project_id)
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '', 'tokens.' || OLD.id || '.delete', 'tokens.delete', 'tokens/' || OLD.id,
            OLD.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;
