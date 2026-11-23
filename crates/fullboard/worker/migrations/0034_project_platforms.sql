CREATE TABLE platform_client_registrations (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT UNIQUE,
    document TEXT NOT NULL CHECK (json_valid(document) AND json_type(document)='object')
) STRICT;

CREATE INDEX platform_client_registrations_project ON platform_client_registrations (project_id,sequence);

INSERT INTO platform_client_registrations (project_id,id,document)
SELECT p.id,nullif(json_extract(client.value,'$."$id"'),''),json(client.value)
FROM platform_projects p, json_each(p.project_metadata,'$.platforms') client
WHERE client.type='object' ORDER BY p.id,client.key;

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

UPDATE platform_projects
SET platform_hosts=CASE WHEN EXISTS (SELECT 1 FROM platform_client_registrations c WHERE c.project_id=platform_projects.id)
      THEN (SELECT hosts FROM platform_registered_hosts h WHERE h.project_id=platform_projects.id)
      ELSE platform_hosts END,
    project_metadata=json_remove(project_metadata,'$.platforms')
WHERE json_type(project_metadata,'$.platforms') IS NOT NULL;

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
