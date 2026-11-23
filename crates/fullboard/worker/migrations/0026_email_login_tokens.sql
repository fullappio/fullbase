DROP TRIGGER platform_email_tokens_contact_changed;
DROP TRIGGER platform_email_tokens_password_changed;
ALTER TABLE platform_email_tokens RENAME TO platform_email_tokens_previous;

CREATE TABLE platform_email_tokens (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('recovery', 'recoveryOtp', 'verification', 'verificationOtp', 'loginOtp', 'magicUrl')),
    proof_digest TEXT NOT NULL,
    destination TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_type(response) = 'object'),
    envelope TEXT CHECK (envelope IS NULL OR json_type(envelope) = 'object'),
    locale TEXT NOT NULL DEFAULT 'en',
    delivery_state TEXT CHECK (delivery_state IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    delivery_attempt_at_ms INTEGER,
    delivery_message_id TEXT,
    code_origin TEXT,
    PRIMARY KEY (project_id, user_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

INSERT INTO platform_email_tokens (
    project_id, user_id, id, kind, proof_digest, destination, expires_at_ms, response,
    envelope, locale, delivery_state, delivery_attempt_at_ms, delivery_message_id
)
SELECT project_id, user_id, id, kind, proof_digest, destination, expires_at_ms, response,
       envelope, locale, delivery_state, delivery_attempt_at_ms, delivery_message_id
FROM platform_email_tokens_previous;

DROP TABLE platform_email_tokens_previous;

CREATE INDEX platform_email_tokens_proof ON platform_email_tokens (project_id, user_id, kind, proof_digest);
CREATE INDEX platform_email_tokens_expiry ON platform_email_tokens (expires_at_ms);
CREATE INDEX platform_email_tokens_pending ON platform_email_tokens (expires_at_ms) WHERE delivery_state = 'pending';

CREATE TRIGGER platform_email_tokens_contact_changed AFTER UPDATE OF email, enabled ON platform_users
WHEN NEW.email IS NOT OLD.email OR NEW.enabled = 0
BEGIN
    DELETE FROM platform_email_tokens WHERE project_id = OLD.project_id AND user_id = OLD.id;
END;

CREATE TRIGGER platform_email_tokens_password_changed AFTER UPDATE OF password_changed_at_ms ON platform_users
WHEN NEW.password_changed_at_ms IS NOT OLD.password_changed_at_ms
BEGIN
    DELETE FROM platform_email_tokens
    WHERE project_id = OLD.project_id AND user_id = OLD.id AND kind IN ('recovery', 'recoveryOtp');
END;
