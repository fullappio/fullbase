CREATE TABLE platform_presences (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    revision TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    UNIQUE (project_id, id),
    UNIQUE (project_id, user_id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_presence_expiry ON platform_presences (expires_at_ms);

CREATE TABLE platform_presence_holds (
    project_id TEXT NOT NULL,
    socket_id TEXT NOT NULL,
    presence_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, socket_id),
    FOREIGN KEY (project_id, presence_id) REFERENCES platform_presences (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_presence_hold_resource ON platform_presence_holds (project_id, presence_id, generation);
CREATE INDEX platform_presence_hold_expiry ON platform_presence_holds (expires_at_ms);

CREATE TRIGGER platform_presence_release AFTER DELETE ON platform_presence_holds
BEGIN
    DELETE FROM platform_presences
    WHERE project_id = OLD.project_id AND id = OLD.presence_id AND generation = OLD.generation
      AND NOT EXISTS (
          SELECT 1 FROM platform_presence_holds h
          WHERE (h.project_id, h.presence_id, h.generation) = (OLD.project_id, OLD.presence_id, OLD.generation)
      );
END;

CREATE TRIGGER platform_presence_deleted BEFORE DELETE ON platform_presences
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    SELECT OLD.project_id, '', 'presences.' || OLD.id || '.delete', 'presence.delete', 'presence/' || OLD.id,
           OLD.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    WHERE EXISTS (SELECT 1 FROM platform_projects p WHERE p.id = OLD.project_id);
END;

CREATE TRIGGER platform_realtime_presence_acl AFTER INSERT ON platform_outbox
WHEN NEW.audit_event IN ('presence.upsert', 'presence.update', 'presence.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id, parent_acl, child_security, resource_version)
    SELECT NEW.id, coalesce(json_extract(NEW.payload, '$."$permissions"'), '[]'), 0, p.generation
    FROM platform_presences p
    WHERE p.project_id = NEW.project_id AND p.id = json_extract(NEW.payload, '$."$id"');
END;

CREATE TRIGGER platform_presence_blocked_user AFTER UPDATE OF enabled ON platform_users
WHEN NEW.enabled = 0 AND OLD.enabled <> NEW.enabled
BEGIN
    DELETE FROM platform_presences WHERE project_id = NEW.project_id AND user_id = NEW.id;
END;
