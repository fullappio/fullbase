-- Account API keys, the user-owned credential the reference keeps in the
-- platform `keys` collection with `resourceType = 'users'`.
--
-- Only a SHA-256 digest of the secret is stored: the plaintext exists in the
-- create response and nowhere else. `scopes` is kept beside the profile because
-- the list query filters on it; `profile` is the response model, same shape as
-- a project key.
CREATE TABLE platform_account_keys (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    secret_digest TEXT NOT NULL CHECK (length(secret_digest) = 64),
    scopes TEXT NOT NULL CHECK (json_valid(scopes) AND json_type(scopes) = 'array'),
    expires_at_ms INTEGER,
    profile TEXT NOT NULL CHECK (json_valid(profile) AND json_type(profile) = 'object'),
    PRIMARY KEY (project_id, user_id, id),
    UNIQUE (project_id, user_id, secret_digest),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_account_keys_expiry
    ON platform_account_keys (expires_at_ms)
    WHERE expires_at_ms IS NOT NULL;

-- A key is a way into the account, so the credential changes that close every
-- other way in close this one too: a password change (including a recovery
-- reset) and an email change. Deleting the user cascades from the foreign key
-- above.
CREATE TRIGGER platform_account_keys_revoke_credentials
AFTER UPDATE OF email, password_hash ON platform_users
WHEN OLD.email IS NOT NEW.email OR OLD.password_hash IS NOT NEW.password_hash
BEGIN
    DELETE FROM platform_account_keys
     WHERE project_id = OLD.project_id AND user_id = OLD.id;
END;