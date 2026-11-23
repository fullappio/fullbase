ALTER TABLE platform_compute_worker_bundles ADD COLUMN r2_key TEXT;
ALTER TABLE platform_site_asset_sets ADD COLUMN object_namespace TEXT;

CREATE TABLE platform_compute_build_objects (
    bucket TEXT NOT NULL CHECK (bucket IN ('BUILDS','SITES')),
    object_key TEXT NOT NULL CHECK (object_key<>''),
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    deployment_sequence TEXT NOT NULL,
    digest TEXT NOT NULL CHECK (length(digest)=64),
    cleanup_from_ms INTEGER NOT NULL,
    published INTEGER NOT NULL DEFAULT 0 CHECK (published IN (0,1)),
    PRIMARY KEY(bucket,object_key)
) STRICT;

CREATE INDEX platform_compute_objects_due ON platform_compute_build_objects(cleanup_from_ms,bucket,object_key);
CREATE INDEX platform_compute_objects_publication
ON platform_compute_build_objects(project_id,deployment_id,deployment_sequence,digest);
