-- Materialize the identity-email ownership rule. The previous UNION ALL view
-- expressed the invariant but could not enforce it; this table adds one owner per
-- (project, lower(email)) and the triggers below reject a second owner on every
-- writer, including imports that write the legacy table directly.

CREATE TABLE platform_identity_email_conflicts (
    project_id TEXT NOT NULL,
    email TEXT NOT NULL,
    owners INTEGER NOT NULL
) STRICT;

INSERT INTO platform_identity_email_conflicts (project_id, email, owners)
SELECT project_id, email, count(DISTINCT user_id)
FROM (
    SELECT project_id, user_id, lower(email) AS email
      FROM platform_legacy_identity_emails
     WHERE email IS NOT NULL AND trim(email) <> ''
    UNION ALL
    SELECT project_id, user_id, lower(provider_email) AS email
      FROM platform_identities
     WHERE provider_email IS NOT NULL AND trim(provider_email) <> ''
)
GROUP BY project_id, email
HAVING count(DISTINCT user_id) > 1;

CREATE TABLE platform_identity_email_owners (
    project_id TEXT NOT NULL,
    email TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (project_id, email),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

-- Backfill one deterministic owner. Any conflict that predates the migration is
-- retained in platform_identity_email_conflicts for the operator to resolve.
INSERT OR IGNORE INTO platform_identity_email_owners (project_id, email, user_id)
SELECT project_id, email, min(user_id)
FROM (
    SELECT project_id, user_id, lower(email) AS email
      FROM platform_legacy_identity_emails
     WHERE email IS NOT NULL AND trim(email) <> ''
    UNION ALL
    SELECT project_id, user_id, lower(provider_email) AS email
      FROM platform_identities
     WHERE provider_email IS NOT NULL AND trim(provider_email) <> ''
)
GROUP BY project_id, email;

CREATE TRIGGER platform_identity_owner_guard_identity_insert
BEFORE INSERT ON platform_identities
WHEN NEW.provider_email IS NOT NULL AND trim(NEW.provider_email) <> ''
BEGIN
    SELECT RAISE(ABORT, 'identity email already owned by another user')
    WHERE EXISTS (
        SELECT 1 FROM platform_identity_email_owners o
        WHERE o.project_id = NEW.project_id AND o.email = lower(NEW.provider_email)
          AND o.user_id <> NEW.user_id
    );
END;

CREATE TRIGGER platform_identity_owner_claim_identity_insert
AFTER INSERT ON platform_identities
WHEN NEW.provider_email IS NOT NULL AND trim(NEW.provider_email) <> ''
BEGIN
    INSERT INTO platform_identity_email_owners (project_id, email, user_id)
    VALUES (NEW.project_id, lower(NEW.provider_email), NEW.user_id)
    ON CONFLICT (project_id, email) DO NOTHING;
END;

CREATE TRIGGER platform_identity_owner_guard_identity_update
BEFORE UPDATE OF provider_email, user_id ON platform_identities
WHEN NEW.provider_email IS NOT NULL AND trim(NEW.provider_email) <> ''
BEGIN
    SELECT RAISE(ABORT, 'identity email already owned by another user')
    WHERE EXISTS (
        SELECT 1 FROM platform_identity_email_owners o
        WHERE o.project_id = NEW.project_id AND o.email = lower(NEW.provider_email)
          AND o.user_id <> NEW.user_id
    );
END;

CREATE TRIGGER platform_identity_owner_release_identity_update
AFTER UPDATE OF provider_email, user_id ON platform_identities
BEGIN
    DELETE FROM platform_identity_email_owners
     WHERE project_id = OLD.project_id AND email = lower(OLD.provider_email)
       AND user_id = OLD.user_id
       AND NOT EXISTS (
           SELECT 1 FROM platform_identities i
            WHERE i.project_id = OLD.project_id AND i.user_id = OLD.user_id
              AND lower(i.provider_email) = lower(OLD.provider_email)
       )
       AND NOT EXISTS (
           SELECT 1 FROM platform_legacy_identity_emails l
            WHERE l.project_id = OLD.project_id AND l.user_id = OLD.user_id
              AND lower(l.email) = lower(OLD.provider_email)
       );
    INSERT INTO platform_identity_email_owners (project_id, email, user_id)
    SELECT NEW.project_id, lower(NEW.provider_email), NEW.user_id
     WHERE NEW.provider_email IS NOT NULL AND trim(NEW.provider_email) <> ''
    ON CONFLICT (project_id, email) DO NOTHING;
END;

CREATE TRIGGER platform_identity_owner_release_identity_delete
AFTER DELETE ON platform_identities
WHEN OLD.provider_email IS NOT NULL AND trim(OLD.provider_email) <> ''
BEGIN
    DELETE FROM platform_identity_email_owners
     WHERE project_id = OLD.project_id AND email = lower(OLD.provider_email)
       AND user_id = OLD.user_id
       AND NOT EXISTS (
           SELECT 1 FROM platform_identities i
            WHERE i.project_id = OLD.project_id AND i.user_id = OLD.user_id
              AND lower(i.provider_email) = lower(OLD.provider_email)
       )
       AND NOT EXISTS (
           SELECT 1 FROM platform_legacy_identity_emails l
            WHERE l.project_id = OLD.project_id AND l.user_id = OLD.user_id
              AND lower(l.email) = lower(OLD.provider_email)
       );
END;

CREATE TRIGGER platform_identity_owner_guard_legacy_insert
BEFORE INSERT ON platform_legacy_identity_emails
WHEN trim(NEW.email) <> ''
BEGIN
    SELECT RAISE(ABORT, 'identity email already owned by another user')
    WHERE EXISTS (
        SELECT 1 FROM platform_identity_email_owners o
        WHERE o.project_id = NEW.project_id AND o.email = lower(NEW.email)
          AND o.user_id <> NEW.user_id
    );
END;

CREATE TRIGGER platform_identity_owner_claim_legacy_insert
AFTER INSERT ON platform_legacy_identity_emails
WHEN trim(NEW.email) <> ''
BEGIN
    INSERT INTO platform_identity_email_owners (project_id, email, user_id)
    VALUES (NEW.project_id, lower(NEW.email), NEW.user_id)
    ON CONFLICT (project_id, email) DO NOTHING;
END;

CREATE TRIGGER platform_identity_owner_guard_legacy_update
BEFORE UPDATE OF email, user_id ON platform_legacy_identity_emails
WHEN trim(NEW.email) <> ''
BEGIN
    SELECT RAISE(ABORT, 'identity email already owned by another user')
    WHERE EXISTS (
        SELECT 1 FROM platform_identity_email_owners o
        WHERE o.project_id = NEW.project_id AND o.email = lower(NEW.email)
          AND o.user_id <> NEW.user_id
    );
END;

CREATE TRIGGER platform_identity_owner_release_legacy_update
AFTER UPDATE OF email, user_id ON platform_legacy_identity_emails
BEGIN
    DELETE FROM platform_identity_email_owners
     WHERE project_id = OLD.project_id AND email = lower(OLD.email)
       AND user_id = OLD.user_id
       AND NOT EXISTS (
           SELECT 1 FROM platform_legacy_identity_emails l
            WHERE l.project_id = OLD.project_id AND l.user_id = OLD.user_id
              AND lower(l.email) = lower(OLD.email)
       )
       AND NOT EXISTS (
           SELECT 1 FROM platform_identities i
            WHERE i.project_id = OLD.project_id AND i.user_id = OLD.user_id
              AND lower(i.provider_email) = lower(OLD.email)
       );
    INSERT INTO platform_identity_email_owners (project_id, email, user_id)
    SELECT NEW.project_id, lower(NEW.email), NEW.user_id
     WHERE trim(NEW.email) <> ''
    ON CONFLICT (project_id, email) DO NOTHING;
END;

CREATE TRIGGER platform_identity_owner_release_legacy_delete
AFTER DELETE ON platform_legacy_identity_emails
WHEN trim(OLD.email) <> ''
BEGIN
    DELETE FROM platform_identity_email_owners
     WHERE project_id = OLD.project_id AND email = lower(OLD.email)
       AND user_id = OLD.user_id
       AND NOT EXISTS (
           SELECT 1 FROM platform_legacy_identity_emails l
            WHERE l.project_id = OLD.project_id AND l.user_id = OLD.user_id
              AND lower(l.email) = lower(OLD.email)
       )
       AND NOT EXISTS (
           SELECT 1 FROM platform_identities i
            WHERE i.project_id = OLD.project_id AND i.user_id = OLD.user_id
              AND lower(i.provider_email) = lower(OLD.email)
       );
END;

ALTER TABLE platform_account_tokens ADD COLUMN delivery_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE platform_mfa_challenges ADD COLUMN delivery_attempts INTEGER NOT NULL DEFAULT 0;
-- Account/User responses always carry impersonatorUserId (null unless the request
-- is impersonating another user). Normalize existing rows and writers that do not
-- build the full profile themselves.
UPDATE platform_users
   SET account_profile = json_set(account_profile, '$.impersonatorUserId', NULL)
 WHERE json_type(account_profile, '$.impersonatorUserId') IS NULL;

CREATE TRIGGER platform_user_impersonator_default_insert
AFTER INSERT ON platform_users
WHEN json_type(NEW.account_profile, '$.impersonatorUserId') IS NULL
BEGIN
    UPDATE platform_users
       SET account_profile = json_set(account_profile, '$.impersonatorUserId', NULL)
     WHERE (project_id, id) = (NEW.project_id, NEW.id);
END;

CREATE TRIGGER platform_user_impersonator_default_update
AFTER UPDATE OF account_profile ON platform_users
WHEN json_type(NEW.account_profile, '$.impersonatorUserId') IS NULL
BEGIN
    UPDATE platform_users
       SET account_profile = json_set(account_profile, '$.impersonatorUserId', NULL)
     WHERE (project_id, id) = (NEW.project_id, NEW.id);
END;
