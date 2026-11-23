ALTER TABLE platform_compute_resources ADD COLUMN execute_roles TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(execute_roles) AND json_type(execute_roles) = 'array');

CREATE TABLE platform_compute_worker_bundles (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    deployment_sequence TEXT NOT NULL,
    resource_kind TEXT NOT NULL CHECK (resource_kind IN ('function', 'site')),
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL,
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    byte_length INTEGER NOT NULL CHECK (byte_length BETWEEN 1 AND 8388608),
    PRIMARY KEY (project_id, deployment_id),
    FOREIGN KEY (project_id, deployment_id) REFERENCES platform_compute_deployments (project_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, resource_kind, resource_id, resource_sequence)
        REFERENCES platform_compute_resources (project_id, kind, id, source_sequence) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER platform_compute_worker_bundle_matches_deployment
BEFORE INSERT ON platform_compute_worker_bundles
WHEN NOT EXISTS (
    SELECT 1 FROM platform_compute_deployments d
    WHERE (d.project_id,d.id,d.source_sequence,d.resource_kind,d.resource_id,d.resource_sequence) =
        (NEW.project_id,NEW.deployment_id,NEW.deployment_sequence,NEW.resource_kind,NEW.resource_id,NEW.resource_sequence)
      AND d.status='ready' AND coalesce(d.adapter,'')<>'static'
)
BEGIN
    SELECT RAISE(ABORT, 'Worker bundle must belong to a ready compute deployment');
END;

CREATE TRIGGER platform_compute_worker_bundle_preserves_identity
BEFORE UPDATE OF project_id,deployment_id,deployment_sequence,resource_kind,resource_id,resource_sequence
ON platform_compute_worker_bundles
WHEN (OLD.project_id,OLD.deployment_id,OLD.deployment_sequence,OLD.resource_kind,OLD.resource_id,OLD.resource_sequence) <>
     (NEW.project_id,NEW.deployment_id,NEW.deployment_sequence,NEW.resource_kind,NEW.resource_id,NEW.resource_sequence)
BEGIN
    SELECT RAISE(ABORT, 'Worker bundle owner cannot change');
END;
