CREATE TABLE platform_compute_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('function','site')),
    last_sequence INTEGER NOT NULL,
    PRIMARY KEY(project_id,kind)
) STRICT;

CREATE TRIGGER platform_compute_remember_generation BEFORE DELETE ON platform_compute_resources
WHEN OLD.source_sequence NOT GLOB '*[^0-9]*'
     AND EXISTS (SELECT 1 FROM platform_projects WHERE id=OLD.project_id)
BEGIN
    INSERT INTO platform_compute_sequences(project_id,kind,last_sequence)
    VALUES (OLD.project_id,OLD.kind,CAST(OLD.source_sequence AS INTEGER))
    ON CONFLICT(project_id,kind) DO UPDATE SET
        last_sequence=max(platform_compute_sequences.last_sequence,excluded.last_sequence);
END;

CREATE TRIGGER platform_compute_remove_domain_rules AFTER DELETE ON platform_compute_resources
BEGIN
    DELETE FROM platform_proxy_rules
    WHERE project_id=OLD.project_id
      AND json_extract(document,'$.deploymentResourceType')=OLD.kind
      AND json_extract(document,'$.deploymentResourceId')=OLD.id
      AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=OLD.source_sequence;
END;
