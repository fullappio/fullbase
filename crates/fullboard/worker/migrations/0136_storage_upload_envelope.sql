ALTER TABLE platform_storage_files ADD COLUMN encryption_envelope TEXT NOT NULL DEFAULT ''
    CHECK (encryption_envelope = '' OR (json_valid(encryption_envelope) AND json_type(encryption_envelope) = 'object'));
ALTER TABLE platform_file_tokens ADD COLUMN source_sequence TEXT;
