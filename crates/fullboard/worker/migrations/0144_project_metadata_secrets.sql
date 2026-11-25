-- P-06: SMTP and LDAP bind passwords must never be stored in clear inside
-- `platform_projects.project_metadata`.
--
-- The worker seals a credential with `auth_secrets::seal`, bound to
-- ("project-metadata", project, field). The sealed value lives in a sibling
-- field so the clear slot stays empty and a row scan is unambiguous:
--
--   smtp.password      -> smtp.sealedPassword      field "smtp.password"
--   ldap.bindPassword  -> ldap.sealedBindPassword  field "ldap.bindPassword"
--
-- `crates/fullboard/migration/src/project_secrets.rs` (`project-secrets-sql`)
-- rewrites the rows recorded below. SQLite has no AES, so the sealing itself is
-- a data migration run with the instance key; this schema migration only makes
-- the remaining clear rows visible, keeps the inventory current for writes made
-- by a worker that still stores a clear password, and rejects a malformed
-- sealed slot.
--
-- `platform_project_plaintext_secrets` is the work list. It is empty once every
-- recorded row has been rewritten; a late write reappears here and in
-- `platform_project_secret_backfill` so a later run seals it too.
--
-- Apply this with the instance key configured on the machine that runs the
-- migration, and rotate `_APP_OPENSSL_KEY_CURRENT` as usual: the command seals
-- with the current version and reseals an older sealed value it finds.

CREATE TABLE platform_project_secret_backfill (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    field TEXT NOT NULL CHECK (field IN ('smtp.password', 'ldap.bindPassword')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, field)
) STRICT;

CREATE INDEX platform_project_secret_backfill_pending
    ON platform_project_secret_backfill (field, updated_at);

-- Clear values still present in project metadata. Both endpoints mask the field
-- in their model (`smtpPassword`/`ldapBindPassword` are `""`), so a non-empty
-- slot here is never a response value: it is storage that still needs sealing.
CREATE VIEW platform_project_plaintext_secrets AS
SELECT p.id AS project_id, 'smtp.password' AS field
  FROM platform_projects p
 WHERE coalesce(length(json_extract(p.project_metadata, '$.smtp.password')), 0) > 0
   AND json_extract(p.project_metadata, '$.smtp.password') <> 'sealed:unavailable'
UNION ALL
SELECT p.id, 'ldap.bindPassword'
  FROM platform_projects p
 WHERE coalesce(length(json_extract(p.project_metadata, '$.ldap.bindPassword')), 0) > 0
   AND json_extract(p.project_metadata, '$.ldap.bindPassword') <> 'sealed:unavailable';

INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at)
SELECT project_id, field,
       strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'),
       strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
  FROM platform_project_plaintext_secrets
 WHERE true
ON CONFLICT (project_id, field) DO NOTHING;

-- Keep the inventory current for a worker that still writes the clear slot, and
-- drop a row as soon as the value has been sealed or cleared.
CREATE TRIGGER platform_project_secret_backfill_insert
AFTER INSERT ON platform_projects
BEGIN
    INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at)
    SELECT NEW.id, 'smtp.password',
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'),
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
     WHERE coalesce(length(json_extract(NEW.project_metadata, '$.smtp.password')), 0) > 0
       AND json_extract(NEW.project_metadata, '$.smtp.password') <> 'sealed:unavailable'
    ON CONFLICT (project_id, field) DO UPDATE SET updated_at = excluded.updated_at;
    INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at)
    SELECT NEW.id, 'ldap.bindPassword',
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'),
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
     WHERE coalesce(length(json_extract(NEW.project_metadata, '$.ldap.bindPassword')), 0) > 0
       AND json_extract(NEW.project_metadata, '$.ldap.bindPassword') <> 'sealed:unavailable'
    ON CONFLICT (project_id, field) DO UPDATE SET updated_at = excluded.updated_at;
END;

CREATE TRIGGER platform_project_secret_backfill_update
AFTER UPDATE OF project_metadata ON platform_projects
BEGIN
    DELETE FROM platform_project_secret_backfill
     WHERE project_id = NEW.id
       AND ((field = 'smtp.password'
             AND coalesce(length(json_extract(NEW.project_metadata, '$.smtp.password')), 0) = 0)
         OR (field = 'ldap.bindPassword'
             AND coalesce(length(json_extract(NEW.project_metadata, '$.ldap.bindPassword')), 0) = 0));
    INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at)
    SELECT NEW.id, 'smtp.password',
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'),
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
     WHERE coalesce(length(json_extract(NEW.project_metadata, '$.smtp.password')), 0) > 0
       AND json_extract(NEW.project_metadata, '$.smtp.password') <> 'sealed:unavailable'
    ON CONFLICT (project_id, field) DO UPDATE SET updated_at = excluded.updated_at;
    INSERT INTO platform_project_secret_backfill (project_id, field, created_at, updated_at)
    SELECT NEW.id, 'ldap.bindPassword',
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'),
           strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')
     WHERE coalesce(length(json_extract(NEW.project_metadata, '$.ldap.bindPassword')), 0) > 0
       AND json_extract(NEW.project_metadata, '$.ldap.bindPassword') <> 'sealed:unavailable'
    ON CONFLICT (project_id, field) DO UPDATE SET updated_at = excluded.updated_at;
END;

-- A sealed slot is written by `auth_secrets::seal`: a JSON string (or an inline
-- object) with a nonce, a ciphertext and a key version. Reject anything else so
-- a typo or a hand-written value never masquerades as an encrypted credential.
-- `sealed:unavailable` stays valid: it records a credential that must rotate.
CREATE TRIGGER platform_project_sealed_shape_insert
BEFORE INSERT ON platform_projects
WHEN (coalesce(length(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')), 0) > 0
      AND json_type(NEW.project_metadata, '$.smtp.sealedPassword') = 'text'
      AND json_extract(NEW.project_metadata, '$.smtp.sealedPassword') <> 'sealed:unavailable'
      AND coalesce(CASE WHEN json_valid(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')) THEN
              json_type(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')) = 'object'
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.version') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.nonce') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.data') IS NOT NULL
          END, 0) = 0)
   OR (coalesce(length(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')), 0) > 0
      AND json_type(NEW.project_metadata, '$.ldap.sealedBindPassword') = 'text'
      AND json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword') <> 'sealed:unavailable'
      AND coalesce(CASE WHEN json_valid(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')) THEN
              json_type(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')) = 'object'
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.version') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.nonce') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.data') IS NOT NULL
          END, 0) = 0)
BEGIN
    SELECT RAISE(ABORT, 'project metadata secret must be a sealed envelope');
END;

CREATE TRIGGER platform_project_sealed_shape_update
BEFORE UPDATE OF project_metadata ON platform_projects
WHEN (coalesce(length(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')), 0) > 0
      AND json_type(NEW.project_metadata, '$.smtp.sealedPassword') = 'text'
      AND json_extract(NEW.project_metadata, '$.smtp.sealedPassword') <> 'sealed:unavailable'
      AND coalesce(CASE WHEN json_valid(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')) THEN
              json_type(json_extract(NEW.project_metadata, '$.smtp.sealedPassword')) = 'object'
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.version') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.nonce') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.smtp.sealedPassword'), '$.data') IS NOT NULL
          END, 0) = 0)
   OR (coalesce(length(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')), 0) > 0
      AND json_type(NEW.project_metadata, '$.ldap.sealedBindPassword') = 'text'
      AND json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword') <> 'sealed:unavailable'
      AND coalesce(CASE WHEN json_valid(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')) THEN
              json_type(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword')) = 'object'
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.version') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.nonce') IS NOT NULL
          AND json_extract(json_extract(NEW.project_metadata, '$.ldap.sealedBindPassword'), '$.data') IS NOT NULL
          END, 0) = 0)
BEGIN
    SELECT RAISE(ABORT, 'project metadata secret must be a sealed envelope');
END;