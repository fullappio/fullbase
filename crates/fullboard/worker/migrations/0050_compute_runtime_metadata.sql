ALTER TABLE platform_compute_deployments
ADD COLUMN runtime_metadata TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(runtime_metadata) AND json_type(runtime_metadata)='object');
