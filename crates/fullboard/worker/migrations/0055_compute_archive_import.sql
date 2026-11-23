CREATE TABLE platform_compute_archives (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    deployment_sequence TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('source','output')),
    filename TEXT NOT NULL CHECK (length(filename) BETWEEN 1 AND 255),
    size INTEGER NOT NULL CHECK (size>0),
    part_count INTEGER NOT NULL CHECK (part_count BETWEEN 1 AND 10000),
    sha256 TEXT NOT NULL CHECK (length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    PRIMARY KEY(project_id,deployment_id,kind),
    FOREIGN KEY(project_id,deployment_id) REFERENCES platform_compute_deployments(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_compute_archive_parts (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 10000),
    object_key TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL CHECK (length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size INTEGER NOT NULL CHECK (size>0),
    PRIMARY KEY(project_id,deployment_id,kind,number),
    FOREIGN KEY(project_id,deployment_id,kind)
        REFERENCES platform_compute_archives(project_id,deployment_id,kind) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER platform_compute_archive_part_removed AFTER DELETE ON platform_compute_archive_parts
BEGIN
    INSERT INTO platform_storage_gc(object_key,remove_after_ms)
    VALUES (OLD.object_key,CAST(unixepoch('subsec')*1000 AS INTEGER))
    ON CONFLICT(object_key) DO NOTHING;
END;
