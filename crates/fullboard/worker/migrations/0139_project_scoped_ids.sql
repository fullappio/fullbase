-- M-09: project keys and client platforms are project-scoped resources with
-- user-supplied IDs. Their uniqueness must be (project_id, id), not id alone.
--
-- `platform_project_keys` carries an explicit unique index, so it can be
-- replaced in place. `platform_client_registrations` declared `id TEXT UNIQUE`
-- inline, which SQLite cannot drop: rebuild the table, preserving every row,
-- its sequence value and the host/trigger/view machinery from 0034.
DROP INDEX IF EXISTS platform_project_keys_ids;
CREATE UNIQUE INDEX platform_project_keys_ids ON platform_project_keys (project_id, id);

DROP TRIGGER IF EXISTS platform_client_registration_inserted;
DROP TRIGGER IF EXISTS platform_client_registration_updated;
DROP TRIGGER IF EXISTS platform_client_registration_deleted;
DROP VIEW IF EXISTS platform_registered_hosts;
ALTER TABLE platform_client_registrations RENAME TO platform_client_registrations_global_ids;

CREATE TABLE platform_client_registrations (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT,
    document TEXT NOT NULL CHECK (json_valid(document) AND json_type(document)='object')
) STRICT;

INSERT INTO platform_client_registrations (sequence, project_id, id, document)
SELECT sequence, project_id, id, document
FROM platform_client_registrations_global_ids
ORDER BY sequence;

DROP TABLE platform_client_registrations_global_ids;

CREATE INDEX platform_client_registrations_project ON platform_client_registrations (project_id,sequence);
CREATE UNIQUE INDEX platform_client_registrations_project_ids ON platform_client_registrations (project_id,id);

CREATE VIEW platform_registered_hosts AS
SELECT p.id AS project_id, (
    SELECT json_group_array(host) FROM (
        SELECT DISTINCT lower(CASE lower(json_extract(client.document,'$.type'))
            WHEN 'web' THEN json_extract(client.document,'$.hostname')
            WHEN 'flutter-web' THEN json_extract(client.document,'$.hostname')
            WHEN 'unity' THEN json_extract(client.document,'$.hostname')
            WHEN 'unknown' THEN NULL
            WHEN 'scheme' THEN NULL
            ELSE CASE WHEN lower(json_extract(client.document,'$.type')) IN (
                'android','apple','windows','linux','flutter-android','react-native-android',
                'flutter-ios','flutter-macos','react-native-ios','apple-ios','apple-macos',
                'apple-watchos','apple-tvos','flutter-windows','flutter-linux'
            ) THEN json_extract(client.document,'$.key') END
        END) AS host FROM (
            SELECT document FROM platform_client_registrations
            WHERE project_id=p.id ORDER BY sequence LIMIT 1000
        ) client
        WHERE host IS NOT NULL AND host<>'' ORDER BY host
    )
) AS hosts FROM platform_projects p;

CREATE TRIGGER platform_client_registration_inserted AFTER INSERT ON platform_client_registrations
BEGIN
    UPDATE platform_projects SET
        platform_hosts=(SELECT hosts FROM platform_registered_hosts WHERE project_id=NEW.project_id),
        project_metadata=json_set(project_metadata,'$.platformsRevision',coalesce(json_extract(project_metadata,'$.platformsRevision'),0)+1)
    WHERE id=NEW.project_id;
END;

CREATE TRIGGER platform_client_registration_updated AFTER UPDATE OF document ON platform_client_registrations
BEGIN
    UPDATE platform_projects SET
        platform_hosts=(SELECT hosts FROM platform_registered_hosts WHERE project_id=NEW.project_id),
        project_metadata=json_set(project_metadata,'$.platformsRevision',coalesce(json_extract(project_metadata,'$.platformsRevision'),0)+1)
    WHERE id=NEW.project_id;
END;

CREATE TRIGGER platform_client_registration_deleted AFTER DELETE ON platform_client_registrations
BEGIN
    UPDATE platform_projects SET
        platform_hosts=(SELECT hosts FROM platform_registered_hosts WHERE project_id=OLD.project_id),
        project_metadata=json_set(project_metadata,'$.platformsRevision',coalesce(json_extract(project_metadata,'$.platformsRevision'),0)+1)
    WHERE id=OLD.project_id;
END;