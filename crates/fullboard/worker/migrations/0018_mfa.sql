ALTER TABLE platform_projects ADD COLUMN display_name TEXT;
ALTER TABLE platform_sessions ADD COLUMN mfa_checked_at_ms INTEGER;

CREATE TABLE platform_mfa (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    totp_id TEXT,
    totp_secret TEXT CHECK (totp_secret IS NULL OR (json_valid(totp_secret) AND json_type(totp_secret) = 'object')),
    totp_verified INTEGER NOT NULL DEFAULT 0 CHECK (totp_verified IN (0, 1)),
    totp_step INTEGER NOT NULL DEFAULT -1 CHECK (totp_step >= -1),
    recovery_codes TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(recovery_codes) AND json_type(recovery_codes) = 'array'),
    revision INTEGER NOT NULL DEFAULT 0,
    mutation_id TEXT,
    PRIMARY KEY (project_id, user_id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE,
    CHECK ((totp_id IS NOT NULL AND totp_secret IS NOT NULL) OR
           (totp_id IS NULL AND totp_secret IS NULL AND totp_verified = 0 AND totp_step = -1))
) STRICT;

INSERT INTO platform_mfa (project_id, user_id) SELECT project_id, id FROM platform_users;

CREATE TRIGGER platform_mfa_initialize AFTER INSERT ON platform_users
BEGIN
    INSERT INTO platform_mfa (project_id, user_id) VALUES (NEW.project_id, NEW.id);
END;

CREATE TABLE platform_mfa_challenges (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    factor TEXT NOT NULL CHECK (factor IN ('totp', 'recoveryCode', 'email', 'phone', 'custom')),
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    code TEXT CHECK (code IS NULL OR (json_valid(code) AND json_type(code) = 'object')),
    destination TEXT,
    locale TEXT NOT NULL DEFAULT 'en',
    delivery_state TEXT CHECK (delivery_state IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    delivery_attempt_at_ms INTEGER,
    delivery_message_id TEXT,
    PRIMARY KEY (project_id, user_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_mfa_challenge_expiry ON platform_mfa_challenges (expires_at_ms);
CREATE INDEX platform_mfa_email_pending ON platform_mfa_challenges (created_at_ms) WHERE delivery_state = 'pending';
