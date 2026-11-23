CREATE TABLE platform_project_sequence (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    last_sequence INTEGER NOT NULL
) STRICT;

INSERT INTO platform_project_sequence
SELECT 1,coalesce(max(max(rowid,CAST(coalesce(json_extract(project_metadata,'$.sourceSequence'),'0') AS INTEGER))),0)
FROM platform_projects;

CREATE VIRTUAL TABLE platform_projects_search USING fts5(terms, tokenize='unicode61 remove_diacritics 2');

INSERT INTO platform_projects_search(rowid,terms)
SELECT rowid,id||' '||coalesce(display_name,'') FROM platform_projects WHERE id<>'console';

CREATE TRIGGER platform_project_catalog_insert AFTER INSERT ON platform_projects
BEGIN
    UPDATE platform_project_sequence SET last_sequence=max(last_sequence,NEW.rowid,
        CAST(coalesce(json_extract(NEW.project_metadata,'$.sourceSequence'),'0') AS INTEGER));
    INSERT INTO platform_projects_search(rowid,terms)
    SELECT NEW.rowid,NEW.id||' '||coalesce(NEW.display_name,'') WHERE NEW.id<>'console';
END;

CREATE TRIGGER platform_project_catalog_import_sequence AFTER UPDATE OF project_metadata ON platform_projects
WHEN json_extract(NEW.project_metadata,'$.sourceSequence') IS NOT json_extract(OLD.project_metadata,'$.sourceSequence')
BEGIN
    UPDATE platform_project_sequence SET last_sequence=max(last_sequence,
        CAST(coalesce(json_extract(NEW.project_metadata,'$.sourceSequence'),'0') AS INTEGER));
END;

CREATE TRIGGER platform_project_catalog_rename AFTER UPDATE OF display_name ON platform_projects
WHEN NEW.id<>'console' AND NEW.display_name IS NOT OLD.display_name
BEGIN
    UPDATE platform_projects_search SET terms=NEW.id||' '||coalesce(NEW.display_name,'') WHERE rowid=NEW.rowid;
END;

CREATE TRIGGER platform_project_catalog_delete AFTER DELETE ON platform_projects
BEGIN
    DELETE FROM platform_projects_search WHERE rowid=OLD.rowid;
    UPDATE platform_outbox SET project_id='',actor_id='',event='',audit_event='',audit_resource='',
        payload='{}',dispatched_at=strftime('%Y-%m-%dT%H:%M:%f+00:00','now')
    WHERE project_id=OLD.id;
END;
