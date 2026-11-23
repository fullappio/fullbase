CREATE TABLE platform_oauth2_login_proofs (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    provider TEXT,
    provider_uid TEXT,
    proof_digest TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    consumed_at_ms INTEGER,
    CHECK ((provider IS NULL) = (provider_uid IS NULL)),
    PRIMARY KEY(project_id,user_id,id),
    UNIQUE(project_id,user_id,proof_digest),
    FOREIGN KEY(project_id,user_id) REFERENCES platform_users(project_id,id) ON DELETE CASCADE,
    FOREIGN KEY(project_id,provider,provider_uid)
        REFERENCES platform_identities(project_id,provider,provider_uid) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_oauth2_login_proofs_expiry ON platform_oauth2_login_proofs(expires_at_ms);

CREATE TRIGGER platform_oauth2_proofs_access_changed
AFTER UPDATE OF enabled,password_changed_at_ms ON platform_users
WHEN NEW.enabled=0 OR NEW.password_changed_at_ms IS NOT OLD.password_changed_at_ms
BEGIN
    DELETE FROM platform_oauth2_login_proofs WHERE project_id=NEW.project_id AND user_id=NEW.id;
END;
