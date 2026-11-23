ALTER TABLE platform_passkeys ADD COLUMN credential_digest TEXT CHECK (credential_digest IS NULL OR length(credential_digest) = 64);
ALTER TABLE platform_passkeys ADD COLUMN challenge_id TEXT;
ALTER TABLE platform_passkeys ADD COLUMN relying_party TEXT;

CREATE UNIQUE INDEX platform_passkeys_credential ON platform_passkeys (project_id, credential_digest)
    WHERE credential_digest IS NOT NULL;

CREATE TABLE platform_passkey_handles (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    PRIMARY KEY(project_id,user_id),
    FOREIGN KEY(project_id,user_id) REFERENCES platform_users(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_passkey_challenges (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    user_id TEXT,
    session_id TEXT,
    passkey_id TEXT,
    configuration TEXT NOT NULL CHECK (length(configuration) = 64),
    challenge TEXT NOT NULL,
    user_handle TEXT,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE,
    CHECK ((user_id IS NULL AND session_id IS NULL AND passkey_id IS NULL AND user_handle IS NULL)
           OR (user_id IS NOT NULL AND session_id IS NOT NULL AND passkey_id IS NOT NULL AND user_handle IS NOT NULL))
) STRICT;

CREATE INDEX platform_passkey_challenge_expiry ON platform_passkey_challenges (expires_at_ms);
CREATE INDEX platform_passkey_challenge_user ON platform_passkey_challenges (project_id, user_id, passkey_id)
    WHERE user_id IS NOT NULL;

CREATE TABLE platform_passkey_tokens (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    proof_digest TEXT NOT NULL CHECK (length(proof_digest) = 64),
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_passkey_token_proof ON platform_passkey_tokens (project_id, user_id, proof_digest);
CREATE INDEX platform_passkey_token_expiry ON platform_passkey_tokens (expires_at_ms);

CREATE VIEW platform_login_proofs AS
    SELECT project_id, user_id, id, kind, proof_digest, destination, expires_at_ms
    FROM platform_account_tokens WHERE kind IN ('magicUrl', 'loginOtp', 'generic')
    UNION ALL
    SELECT project_id, user_id, id, 'passkey', proof_digest, NULL, expires_at_ms
    FROM platform_passkey_tokens;

CREATE TRIGGER platform_passkey_registration_removed AFTER DELETE ON platform_passkeys
WHEN OLD.challenge_id IS NOT NULL
BEGIN
    DELETE FROM platform_passkey_challenges WHERE project_id=OLD.project_id AND id=OLD.challenge_id;
END;

CREATE TRIGGER platform_passkey_registration_replaced AFTER UPDATE OF challenge_id ON platform_passkeys
WHEN OLD.challenge_id IS NOT NULL AND NEW.challenge_id IS NOT OLD.challenge_id
BEGIN
    DELETE FROM platform_passkey_challenges WHERE project_id=OLD.project_id AND id=OLD.challenge_id;
END;

CREATE TRIGGER platform_passkey_tokens_user_disabled AFTER UPDATE OF enabled ON platform_users
WHEN NEW.enabled=0
BEGIN
    DELETE FROM platform_passkey_tokens WHERE project_id=OLD.project_id AND user_id=OLD.id;
END;
