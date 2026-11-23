CREATE TABLE platform_storage_buckets (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    generation TEXT NOT NULL UNIQUE,
    policy_revision INTEGER NOT NULL DEFAULT 0,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, id, generation)
) STRICT;

CREATE TABLE platform_storage_files (
    project_id TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    bucket_generation TEXT NOT NULL,
    id TEXT NOT NULL,
    object_key TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('uploading', 'ready')),
    reserved_until_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    actor_id TEXT NOT NULL DEFAULT '',
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, bucket_id, id),
    FOREIGN KEY (project_id, bucket_id, bucket_generation)
        REFERENCES platform_storage_buckets (project_id, id, generation) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_storage_upload_expiry ON platform_storage_files (reserved_until_ms)
WHERE state = 'uploading';

CREATE TABLE platform_storage_gc (
    object_key TEXT PRIMARY KEY NOT NULL,
    remove_after_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX platform_storage_gc_due ON platform_storage_gc (remove_after_ms, object_key);

CREATE TRIGGER platform_storage_bucket_created AFTER INSERT ON platform_storage_buckets
WHEN NEW.policy_revision = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'buckets.' || NEW.id || '.create', 'bucket.create', 'bucket/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_bucket_updated AFTER UPDATE OF policy_revision ON platform_storage_buckets
WHEN NEW.policy_revision > OLD.policy_revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'buckets.' || NEW.id || '.update', 'bucket.update', 'bucket/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_file_ready AFTER UPDATE OF state ON platform_storage_files
WHEN OLD.state = 'uploading' AND NEW.state = 'ready'
BEGIN
    UPDATE platform_storage_buckets
    SET response = json_set(response, '$.totalSize',
        coalesce(json_extract(response, '$.totalSize'), 0) + json_extract(NEW.response, '$.sizeActual'))
    WHERE project_id = NEW.project_id AND id = NEW.bucket_id AND generation = NEW.bucket_generation;

    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.actor_id, 'buckets.' || NEW.bucket_id || '.files.' || NEW.id || '.create',
            'file.create', 'file/' || NEW.id, NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_file_updated AFTER UPDATE OF revision ON platform_storage_files
WHEN OLD.state = 'ready' AND NEW.state = 'ready' AND NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.actor_id, 'buckets.' || NEW.bucket_id || '.files.' || NEW.id || '.update',
            'file.update', 'file/' || NEW.id, NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_file_cleanup AFTER DELETE ON platform_storage_files
BEGIN
    -- An interrupted put may still complete. Its private key has a cleanup
    -- deadline after the reservation window and can never address a newer file.
    INSERT INTO platform_storage_gc (object_key, remove_after_ms)
    VALUES (OLD.object_key, CASE WHEN OLD.state = 'uploading' THEN OLD.reserved_until_ms + 300000 ELSE 0 END)
    ON CONFLICT (object_key) DO UPDATE SET remove_after_ms = max(remove_after_ms, excluded.remove_after_ms);

    UPDATE platform_storage_buckets
    SET response = json_set(response, '$.totalSize', max(0,
        coalesce(json_extract(response, '$.totalSize'), 0) - json_extract(OLD.response, '$.sizeActual')))
    WHERE OLD.state = 'ready' AND project_id = OLD.project_id AND id = OLD.bucket_id AND generation = OLD.bucket_generation;
END;
