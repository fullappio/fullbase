DROP TRIGGER platform_email_tokens_contact_changed;
DROP TRIGGER platform_email_tokens_password_changed;

CREATE TABLE platform_account_tokens (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('recovery', 'recoveryOtp', 'verification', 'verificationOtp', 'loginOtp', 'magicUrl', 'generic')),
    proof_digest TEXT NOT NULL,
    destination TEXT,
    expires_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_type(response) = 'object'),
    envelope TEXT CHECK (envelope IS NULL OR json_type(envelope) = 'object'),
    locale TEXT NOT NULL DEFAULT 'en',
    delivery_state TEXT CHECK (delivery_state IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    delivery_attempt_at_ms INTEGER,
    delivery_message_id TEXT,
    code_origin TEXT,
    CHECK (
        (kind = 'generic' AND destination IS NULL AND envelope IS NULL AND delivery_state IS NULL AND code_origin IS NULL)
        OR (kind <> 'generic' AND destination IS NOT NULL)
    ),
    PRIMARY KEY (project_id, user_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

INSERT INTO platform_account_tokens (
    project_id, user_id, id, kind, proof_digest, destination, expires_at_ms, response,
    envelope, locale, delivery_state, delivery_attempt_at_ms, delivery_message_id, code_origin
)
SELECT project_id, user_id, id, kind, proof_digest, destination, expires_at_ms, response,
       envelope, locale, delivery_state, delivery_attempt_at_ms, delivery_message_id, code_origin
FROM platform_email_tokens;

DROP TABLE platform_email_tokens;

CREATE INDEX platform_account_tokens_proof ON platform_account_tokens (project_id, user_id, kind, proof_digest);
CREATE INDEX platform_account_tokens_expiry ON platform_account_tokens (expires_at_ms);
CREATE INDEX platform_account_tokens_pending ON platform_account_tokens (expires_at_ms) WHERE delivery_state = 'pending';

CREATE TRIGGER platform_account_tokens_contact_changed AFTER UPDATE OF email, enabled ON platform_users
WHEN NEW.email IS NOT OLD.email OR NEW.enabled = 0
BEGIN
    DELETE FROM platform_account_tokens
    WHERE project_id = OLD.project_id AND user_id = OLD.id AND kind <> 'generic';
END;

CREATE TRIGGER platform_account_tokens_password_changed AFTER UPDATE OF password_changed_at_ms ON platform_users
WHEN NEW.password_changed_at_ms IS NOT OLD.password_changed_at_ms
BEGIN
    DELETE FROM platform_account_tokens
    WHERE project_id = OLD.project_id AND user_id = OLD.id AND kind IN ('recovery', 'recoveryOtp');
END;
