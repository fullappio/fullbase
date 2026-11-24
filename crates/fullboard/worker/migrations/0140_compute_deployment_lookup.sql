-- Deployment list/delete lookups are always scoped to one function or site
-- (`project_id, kind, resource_id`). Without an index every deployment list
-- scanned all deployments of the project; the branch preview index is partial
-- on ready VCS builds and cannot serve the general listing.
CREATE INDEX IF NOT EXISTS platform_compute_deployments_by_resource
    ON platform_compute_deployments(
        project_id,
        resource_kind,
        resource_id,
        resource_sequence,
        source_sequence DESC,
        created_at_ms DESC,
        id
    );