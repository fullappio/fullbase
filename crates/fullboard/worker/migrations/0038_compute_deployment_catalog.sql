CREATE TABLE platform_compute_resources (
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('function','site')),
    id TEXT NOT NULL,
    source_sequence TEXT NOT NULL CHECK (source_sequence<>''),
    active_deployment_id TEXT NOT NULL DEFAULT '',
    revision TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    PRIMARY KEY(project_id,kind,id),
    UNIQUE(project_id,kind,id,source_sequence)
) STRICT;

CREATE TABLE platform_compute_deployments (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    resource_kind TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL,
    source_sequence TEXT NOT NULL CHECK (source_sequence<>''),
    created_at_ms INTEGER NOT NULL,
    provider_branch TEXT NOT NULL DEFAULT '',
    installation_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,resource_kind,resource_id,resource_sequence)
        REFERENCES platform_compute_resources(project_id,kind,id,source_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_compute_branch_deployments ON platform_compute_deployments(
    project_id,resource_kind,resource_id,resource_sequence,provider_branch,
    created_at_ms DESC,length(source_sequence) DESC,source_sequence DESC
) WHERE status='ready' AND installation_id<>'';

CREATE TRIGGER platform_compute_resource_revised AFTER UPDATE OF active_deployment_id,source_sequence
ON platform_compute_resources
BEGIN
    UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16)))
    WHERE project_id=NEW.project_id AND kind=NEW.kind AND id=NEW.id;
END;

CREATE TRIGGER platform_compute_deployment_inserted AFTER INSERT ON platform_compute_deployments
BEGIN
    UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16)))
    WHERE project_id=NEW.project_id AND kind=NEW.resource_kind AND id=NEW.resource_id;
END;

CREATE TRIGGER platform_compute_deployment_revised AFTER UPDATE ON platform_compute_deployments
BEGIN
    UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16)))
    WHERE project_id=NEW.project_id AND kind=NEW.resource_kind AND id=NEW.resource_id;
END;

CREATE TRIGGER platform_compute_deployment_deleted AFTER DELETE ON platform_compute_deployments
BEGIN
    UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16)))
    WHERE project_id=OLD.project_id AND kind=OLD.resource_kind AND id=OLD.resource_id;
END;
