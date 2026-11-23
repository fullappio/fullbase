CREATE TABLE platform_compute_uploads (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    source_size INTEGER NOT NULL CHECK (source_size>0),
    parts INTEGER NOT NULL CHECK (parts BETWEEN 1 AND 10000),
    received INTEGER NOT NULL DEFAULT 0 CHECK (received BETWEEN 0 AND parts),
    options TEXT NOT NULL CHECK (json_valid(options) AND json_type(options)='object'),
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id,deployment_id),
    FOREIGN KEY(project_id,deployment_id)
        REFERENCES platform_compute_deployments(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_compute_upload_parts (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 10000),
    object_key TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL CHECK (length(sha256)=64),
    size INTEGER NOT NULL CHECK (size>0),
    PRIMARY KEY(project_id,deployment_id,number),
    FOREIGN KEY(project_id,deployment_id)
        REFERENCES platform_compute_uploads(project_id,deployment_id) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER platform_compute_upload_part_received AFTER INSERT ON platform_compute_upload_parts
BEGIN
    UPDATE platform_compute_uploads SET received=received+1
    WHERE (project_id,deployment_id)=(NEW.project_id,NEW.deployment_id);
END;

CREATE TRIGGER platform_compute_upload_part_removed AFTER DELETE ON platform_compute_upload_parts
BEGIN
    INSERT INTO platform_storage_gc(object_key,remove_after_ms)
    VALUES (OLD.object_key,CAST(unixepoch('subsec')*1000 AS INTEGER))
    ON CONFLICT(object_key) DO NOTHING;
END;

CREATE TABLE platform_compute_build_intents (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id,deployment_id),
    FOREIGN KEY(project_id,deployment_id)
        REFERENCES platform_compute_uploads(project_id,deployment_id) ON DELETE CASCADE
) STRICT;
