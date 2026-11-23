CREATE TABLE platform_compute_deployment_sequences (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects(id) ON DELETE CASCADE,
    last_sequence INTEGER NOT NULL CHECK (last_sequence>0)
) STRICT;

INSERT INTO platform_compute_deployment_sequences(project_id,last_sequence)
SELECT project_id,max(CAST(source_sequence AS INTEGER)) FROM platform_compute_deployments
WHERE source_sequence NOT GLOB '*[^0-9]*' AND CAST(source_sequence AS INTEGER)>0
GROUP BY project_id;

CREATE TRIGGER platform_compute_remember_deployment_sequence AFTER INSERT ON platform_compute_deployments
WHEN NEW.source_sequence NOT GLOB '*[^0-9]*' AND CAST(NEW.source_sequence AS INTEGER)>0
BEGIN
    INSERT INTO platform_compute_deployment_sequences(project_id,last_sequence)
    VALUES (NEW.project_id,CAST(NEW.source_sequence AS INTEGER))
    ON CONFLICT(project_id) DO UPDATE SET last_sequence=max(last_sequence,excluded.last_sequence);
END;
