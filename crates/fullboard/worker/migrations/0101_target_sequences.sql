-- The reference orders a message's recipients by the project-wide `$sequence` of the target documents.
-- Targets live inside `platform_users.account_profile`, where the old view derived a per-user index from
-- the array position, so targets of different users had no common order. This side table keeps the
-- project-wide creation order; the triggers below keep it aligned with every writer of `$.targets`.

CREATE TABLE platform_messaging_target_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    PRIMARY KEY (project_id, user_id, target_id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_target_sequence_order
    ON platform_messaging_target_sequences (project_id, sequence);

-- Targets already stored keep the sequence of the document they came from.
INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
SELECT u.project_id, u.id, json_extract(entry.value, '$."$id"'),
       CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER)
FROM platform_users u, json_each(u.account_profile, '$.targets') entry
WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
  AND json_type(entry.value, '$."$sequence"') IN ('integer', 'text')
  AND CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER) > 0;

-- Targets without one are allocated after the project's current high-water mark, oldest first.
WITH pending AS MATERIALIZED (
    SELECT u.project_id, u.id AS user_id, json_extract(entry.value, '$."$id"') AS target_id,
           coalesce(json_extract(entry.value, '$.$createdAt'), '') AS created_at
    FROM platform_users u, json_each(u.account_profile, '$.targets') entry
    WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
      AND NOT EXISTS (
        SELECT 1 FROM platform_messaging_target_sequences ordered
        WHERE (ordered.project_id, ordered.user_id, ordered.target_id)
            = (u.project_id, u.id, json_extract(entry.value, '$."$id"'))
      )
), base AS MATERIALIZED (
    SELECT project_id, coalesce(max(sequence), 0) AS last
    FROM platform_messaging_target_sequences GROUP BY project_id
)
INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
SELECT pending.project_id, pending.user_id, pending.target_id,
       coalesce(base.last, 0) + row_number() OVER (
           PARTITION BY pending.project_id
           ORDER BY pending.created_at, pending.user_id, pending.target_id
       )
FROM pending LEFT JOIN base ON base.project_id = pending.project_id;

CREATE TRIGGER platform_messaging_target_sequences_insert
AFTER INSERT ON platform_users
BEGIN
    INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
    SELECT NEW.project_id, NEW.id, target.id, target.sequence
    FROM (
        SELECT json_extract(entry.value, '$."$id"') AS id,
               CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER) AS sequence
        FROM json_each(NEW.account_profile, '$.targets') entry
        WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
          AND json_type(entry.value, '$."$sequence"') IN ('integer', 'text')
          AND CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER) > 0
    ) target;

    INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
    SELECT NEW.project_id, NEW.id, target.id, base.last + row_number() OVER (ORDER BY target.position)
    FROM (
        SELECT json_extract(entry.value, '$."$id"') AS id, CAST(entry.key AS INTEGER) AS position
        FROM json_each(NEW.account_profile, '$.targets') entry
        WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
    ) target
    CROSS JOIN (
        SELECT coalesce(max(sequence), 0) AS last
        FROM platform_messaging_target_sequences WHERE project_id = NEW.project_id
    ) base
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_messaging_target_sequences ordered
        WHERE (ordered.project_id, ordered.user_id, ordered.target_id) = (NEW.project_id, NEW.id, target.id)
    );
END;

CREATE TRIGGER platform_messaging_target_sequences_update
AFTER UPDATE OF account_profile ON platform_users
WHEN json_extract(NEW.account_profile, '$.targets') IS NOT json_extract(OLD.account_profile, '$.targets')
BEGIN
    DELETE FROM platform_messaging_target_sequences
    WHERE (project_id, user_id) = (NEW.project_id, NEW.id)
      AND NOT EXISTS (
        SELECT 1 FROM json_each(NEW.account_profile, '$.targets') entry
        WHERE entry.type = 'object'
          AND json_extract(entry.value, '$."$id"') = platform_messaging_target_sequences.target_id
      );

    INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
    SELECT NEW.project_id, NEW.id, target.id, target.sequence
    FROM (
        SELECT json_extract(entry.value, '$."$id"') AS id,
               CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER) AS sequence
        FROM json_each(NEW.account_profile, '$.targets') entry
        WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
          AND json_type(entry.value, '$."$sequence"') IN ('integer', 'text')
          AND CAST(json_extract(entry.value, '$."$sequence"') AS INTEGER) > 0
    ) target;

    INSERT OR IGNORE INTO platform_messaging_target_sequences (project_id, user_id, target_id, sequence)
    SELECT NEW.project_id, NEW.id, target.id, base.last + row_number() OVER (ORDER BY target.position)
    FROM (
        SELECT json_extract(entry.value, '$."$id"') AS id, CAST(entry.key AS INTEGER) AS position
        FROM json_each(NEW.account_profile, '$.targets') entry
        WHERE entry.type = 'object' AND json_type(entry.value, '$."$id"') = 'text'
    ) target
    CROSS JOIN (
        SELECT coalesce(max(sequence), 0) AS last
        FROM platform_messaging_target_sequences WHERE project_id = NEW.project_id
    ) base
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_messaging_target_sequences ordered
        WHERE (ordered.project_id, ordered.user_id, ordered.target_id) = (NEW.project_id, NEW.id, target.id)
    );
END;

DROP VIEW platform_messaging_targets;
CREATE VIEW platform_messaging_targets AS
SELECT u.project_id, u.id AS user_id, json_extract(target.value, '$."$id"') AS id,
       json_extract(target.value, '$.providerType') AS provider_type,
       json_extract(target.value, '$.providerId') AS provider_id,
       json_extract(target.value, '$.identifier') AS identifier,
       coalesce(ordered.sequence, 0) AS sequence,
       coalesce(json_extract(u.account_profile, '$.name'), '') AS user_name,
       json_object(
          '$id', json_extract(target.value, '$."$id"'),
          '$createdAt', coalesce(json_extract(target.value, '$."$createdAt"'), ''),
          '$updatedAt', coalesce(json_extract(target.value, '$."$updatedAt"'), ''),
          'name', coalesce(json_extract(target.value, '$.name'), ''),
          'userId', u.id,
          'providerId', json_extract(target.value, '$.providerId'),
          'providerType', coalesce(json_extract(target.value, '$.providerType'), ''),
          'identifier', coalesce(json_extract(target.value, '$.identifier'), ''),
          'expired', json(CASE WHEN json_extract(target.value, '$.expired')=1 THEN 'true' ELSE 'false' END)
       ) AS response
FROM platform_users u, json_each(u.account_profile,'$.targets') target
LEFT JOIN platform_messaging_target_sequences ordered
  ON (ordered.project_id, ordered.user_id, ordered.target_id)
   = (u.project_id, u.id, json_extract(target.value, '$."$id"'))
WHERE target.type='object' AND json_type(target.value, '$."$id"')='text';