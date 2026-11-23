ALTER TABLE platform_users ADD COLUMN prefs_revision INTEGER NOT NULL DEFAULT 0 CHECK (prefs_revision >= 0);

CREATE TABLE platform_outbox (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    event TEXT NOT NULL,
    audit_event TEXT NOT NULL,
    audit_resource TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL,
    dispatched_at TEXT
) STRICT;

CREATE INDEX platform_outbox_pending ON platform_outbox (id) WHERE dispatched_at IS NULL;

CREATE TRIGGER platform_user_prefs_updated
AFTER UPDATE OF prefs_revision ON platform_users
WHEN NEW.prefs_revision > OLD.prefs_revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (
        NEW.project_id,
        NEW.id,
        'users.' || NEW.id || '.update.prefs',
        'user.update',
        'user/' || NEW.id,
        NEW.account_profile,
        json_extract(NEW.account_profile, '$."$updatedAt"')
    );
END;
