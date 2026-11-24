-- S3 multipart uploads.
--
-- A multipart upload stages an ordinary FILES row in the `uploading` state and
-- an R2 multipart upload on that row's object key. `platform_s3_uploads` maps
-- the S3 uploadId to the staging row; the row's own `upload_id` column holds the
-- R2 upload id, so the scheduled storage collector aborts an abandoned upload
-- exactly like a Storage API multipart upload. The foreign key deletes the S3
-- record with its staging object, and `s3_upload_id` marks the row so a retry
-- and a listing never confuse it with a Storage API multipart upload.

ALTER TABLE platform_storage_files ADD COLUMN s3_upload_id TEXT;

CREATE UNIQUE INDEX platform_storage_files_s3_upload
    ON platform_storage_files (project_id, s3_upload_id)
    WHERE s3_upload_id IS NOT NULL;

CREATE TABLE platform_s3_uploads (
    project_id TEXT NOT NULL,
    upload_id TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    bucket_generation TEXT NOT NULL,
    file_id TEXT NOT NULL,
    object_key TEXT NOT NULL UNIQUE,
    key TEXT NOT NULL,
    folder TEXT NOT NULL,
    name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    metadata TEXT NOT NULL CHECK (json_valid(metadata) AND json_type(metadata) = 'object'),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, upload_id),
    FOREIGN KEY (object_key) REFERENCES platform_storage_files (object_key) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_s3_uploads_bucket ON platform_s3_uploads (project_id, bucket_id, created_ms);