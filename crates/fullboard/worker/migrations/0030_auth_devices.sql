CREATE TABLE platform_auth_devices (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    secret_digest TEXT NOT NULL CHECK (length(secret_digest) = 64),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    active_user_id TEXT,
    active_session_id TEXT,
    client_metadata TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(client_metadata) AND json_type(client_metadata) = 'object'),
    PRIMARY KEY (project_id, id),
    CHECK ((active_user_id IS NULL) = (active_session_id IS NULL))
) STRICT;

CREATE INDEX platform_auth_devices_expiry ON platform_auth_devices (expires_at_ms);

-- A surviving session can be adopted again when its expired device has been swept.
ALTER TABLE platform_sessions ADD COLUMN device_id TEXT;
ALTER TABLE platform_sessions ADD COLUMN source_session_sequence INTEGER;
CREATE INDEX platform_sessions_device ON platform_sessions (project_id, device_id, user_id, id)
    WHERE device_id IS NOT NULL;

CREATE TRIGGER platform_auth_devices_clear_session AFTER DELETE ON platform_sessions
WHEN OLD.device_id IS NOT NULL
BEGIN
    UPDATE platform_auth_devices
    SET active_session_id = NULL, active_user_id = NULL,
        updated_at_ms = max(updated_at_ms, CAST(unixepoch('subsec') * 1000 AS INTEGER))
    WHERE project_id = OLD.project_id AND id = OLD.device_id
      AND active_user_id = OLD.user_id AND active_session_id = OLD.id;
END;

CREATE TRIGGER platform_auth_devices_extend AFTER UPDATE OF expires_at_ms ON platform_sessions
WHEN NEW.device_id IS NOT NULL AND NEW.expires_at_ms > OLD.expires_at_ms
BEGIN
    UPDATE platform_auth_devices
    SET expires_at_ms = NEW.expires_at_ms,
        updated_at_ms = max(updated_at_ms, CAST(unixepoch('subsec') * 1000 AS INTEGER))
    WHERE project_id = NEW.project_id AND id = NEW.device_id AND expires_at_ms < NEW.expires_at_ms;
END;

DROP TRIGGER platform_session_started;
CREATE TRIGGER platform_session_started AFTER INSERT ON platform_sessions
WHEN NEW.native_session = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.user_id, 'users.' || NEW.user_id || '.sessions.' || NEW.id || '.create',
            'session.create', 'user/' || NEW.user_id, NEW.response, json_extract(NEW.response, '$."$createdAt"'));

    UPDATE platform_users SET registration_nonce = NULL WHERE project_id = NEW.project_id AND id = NEW.user_id
        AND registration_nonce = NEW.secret_digest;

    -- Replacing a session on this device must not use a slot from another device.
    DELETE FROM platform_sessions WHERE project_id = NEW.project_id AND user_id = NEW.user_id
      AND device_id = NEW.device_id AND id <> NEW.id;

    DELETE FROM platform_sessions WHERE rowid IN (
        SELECT s.rowid FROM platform_sessions s JOIN platform_projects p ON p.id = s.project_id
        WHERE s.project_id = NEW.project_id AND s.user_id = NEW.user_id
          AND coalesce(json_extract(p.auth_policy, '$.maxSessions'), 10) > 0
        ORDER BY (NEW.device_id IS NOT NULL AND s.id = NEW.id) DESC,
                 s.created_at_ms DESC, (s.id = NEW.id) DESC, s.id DESC
        LIMIT -1 OFFSET coalesce((SELECT json_extract(auth_policy, '$.maxSessions')
                                  FROM platform_projects WHERE id = NEW.project_id), 10)
    );
END;
