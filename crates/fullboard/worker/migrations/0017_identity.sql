ALTER TABLE platform_projects ADD COLUMN auth_policy TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(auth_policy) AND json_type(auth_policy) = 'object');
UPDATE platform_projects SET auth_policy = '{"limit":1}' WHERE id = 'console';

ALTER TABLE platform_users ADD COLUMN email TEXT;
ALTER TABLE platform_users ADD COLUMN password_hash TEXT;
ALTER TABLE platform_users ADD COLUMN password_algorithm TEXT NOT NULL DEFAULT 'argon2';
ALTER TABLE platform_users ADD COLUMN password_options TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(password_options) AND json_type(password_options) = 'object');
ALTER TABLE platform_users ADD COLUMN password_changed_at_ms INTEGER;
ALTER TABLE platform_users ADD COLUMN password_history TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(password_history) AND json_type(password_history) = 'array');
ALTER TABLE platform_users ADD COLUMN native_registration INTEGER NOT NULL DEFAULT 0;
ALTER TABLE platform_users ADD COLUMN registration_nonce TEXT;

UPDATE platform_users SET email = lower(nullif(json_extract(account_profile, '$.email'), ''));
CREATE UNIQUE INDEX platform_users_email ON platform_users (project_id, email) WHERE email IS NOT NULL;

ALTER TABLE platform_sessions ADD COLUMN response TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(response) AND json_type(response) = 'object');
ALTER TABLE platform_sessions ADD COLUMN native_session INTEGER NOT NULL DEFAULT 0;
CREATE INDEX platform_sessions_recency ON platform_sessions (project_id, user_id, created_at_ms DESC, id DESC);

CREATE TABLE platform_identity_emails (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    email TEXT NOT NULL,
    PRIMARY KEY (project_id, user_id, email),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX platform_identity_email_lookup ON platform_identity_emails (project_id, email);

CREATE TABLE platform_auth_attempts (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    subject TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL CHECK (attempts >= 0),
    PRIMARY KEY (project_id, subject, expires_at_ms)
) STRICT;
CREATE INDEX platform_auth_attempt_expiry ON platform_auth_attempts (expires_at_ms);

CREATE TRIGGER platform_user_registered AFTER INSERT ON platform_users
WHEN NEW.native_registration = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.id, 'users.' || NEW.id || '.create', 'user.create', 'user/' || NEW.id,
            NEW.account_profile, json_extract(NEW.account_profile, '$."$createdAt"'));
END;

CREATE TRIGGER platform_session_started AFTER INSERT ON platform_sessions
WHEN NEW.native_session = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.user_id, 'users.' || NEW.user_id || '.sessions.' || NEW.id || '.create',
            'session.create', 'user/' || NEW.user_id, NEW.response, json_extract(NEW.response, '$."$createdAt"'));

    UPDATE platform_users SET registration_nonce = NULL WHERE project_id = NEW.project_id AND id = NEW.user_id
        AND registration_nonce = NEW.secret_digest;

    DELETE FROM platform_sessions WHERE rowid IN (
        SELECT s.rowid FROM platform_sessions s JOIN platform_projects p ON p.id = s.project_id
        WHERE s.project_id = NEW.project_id AND s.user_id = NEW.user_id
          AND coalesce(json_extract(p.auth_policy, '$.maxSessions'), 10) > 0
        ORDER BY s.created_at_ms DESC, (s.id = NEW.id) DESC, s.id DESC
        LIMIT -1 OFFSET coalesce((SELECT json_extract(auth_policy, '$.maxSessions')
                                  FROM platform_projects WHERE id = NEW.project_id), 10)
    );
END;
