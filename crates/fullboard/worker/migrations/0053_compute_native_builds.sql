ALTER TABLE platform_compute_build_intents ADD COLUMN lease TEXT NOT NULL DEFAULT '';
ALTER TABLE platform_compute_build_intents ADD COLUMN lease_until_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE platform_compute_build_intents ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;

CREATE INDEX platform_compute_build_intents_due
ON platform_compute_build_intents(lease_until_ms,created_at_ms,project_id,deployment_id);

CREATE TRIGGER platform_compute_build_drop_canceled AFTER UPDATE OF status ON platform_compute_deployments
WHEN NEW.status='canceled' AND OLD.status<>'canceled'
BEGIN
    DELETE FROM platform_compute_build_intents WHERE (project_id,deployment_id)=(NEW.project_id,NEW.id);
END;
