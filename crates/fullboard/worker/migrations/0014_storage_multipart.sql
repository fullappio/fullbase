ALTER TABLE platform_storage_files ADD COLUMN multipart INTEGER NOT NULL DEFAULT 0 CHECK (multipart IN (0, 1));
ALTER TABLE platform_storage_files ADD COLUMN upload_owner TEXT NOT NULL DEFAULT '';
ALTER TABLE platform_storage_files ADD COLUMN upload_mime TEXT NOT NULL DEFAULT '';
ALTER TABLE platform_storage_files ADD COLUMN upload_id TEXT;
ALTER TABLE platform_storage_files ADD COLUMN lock_token TEXT;
ALTER TABLE platform_storage_files ADD COLUMN lock_until_ms INTEGER NOT NULL DEFAULT 0;

CREATE TABLE platform_storage_parts (
    object_key TEXT NOT NULL REFERENCES platform_storage_files (object_key) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 10000),
    length INTEGER NOT NULL CHECK (length > 0),
    sha256 TEXT NOT NULL,
    md5 TEXT NOT NULL,
    etag TEXT,
    PRIMARY KEY (object_key, number)
) STRICT;

CREATE TABLE platform_storage_upload_gc (
    object_key TEXT NOT NULL,
    upload_id TEXT NOT NULL,
    PRIMARY KEY (object_key, upload_id)
) STRICT;

CREATE TRIGGER platform_storage_upload_cleanup AFTER DELETE ON platform_storage_files
WHEN OLD.state = 'uploading' AND OLD.upload_id IS NOT NULL
BEGIN
    INSERT INTO platform_storage_upload_gc (object_key, upload_id)
    VALUES (OLD.object_key, OLD.upload_id)
    ON CONFLICT DO NOTHING;
END;
