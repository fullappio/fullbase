ALTER TABLE platform_compute_resources ADD COLUMN document TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(document) AND json_type(document)='object');
ALTER TABLE platform_compute_deployments ADD COLUMN document TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(document) AND json_type(document)='object');

CREATE VIRTUAL TABLE platform_compute_search USING fts5(terms, tokenize='unicode61 remove_diacritics 2');

CREATE VIEW platform_compute_search_terms AS
SELECT rowid AS resource_rowid,
       trim(id||' '||coalesce(json_extract(document,'$.name'),'')||' '||
           coalesce(json_extract(document,'$.description'),'')||' '||
           coalesce(json_extract(document,'$.runtime'),json_extract(document,'$.framework'),'')) AS terms
FROM platform_compute_resources;

INSERT INTO platform_compute_search(rowid,terms)
SELECT resource_rowid,terms FROM platform_compute_search_terms;

CREATE TRIGGER platform_compute_search_insert AFTER INSERT ON platform_compute_resources
BEGIN
    INSERT INTO platform_compute_search(rowid,terms)
    SELECT resource_rowid,terms FROM platform_compute_search_terms WHERE resource_rowid=NEW.rowid;
END;

CREATE TRIGGER platform_compute_search_change AFTER UPDATE OF document,id ON platform_compute_resources
BEGIN
    DELETE FROM platform_compute_search WHERE rowid=OLD.rowid;
    INSERT INTO platform_compute_search(rowid,terms)
    SELECT resource_rowid,terms FROM platform_compute_search_terms WHERE resource_rowid=NEW.rowid;
END;

CREATE TRIGGER platform_compute_search_remove AFTER DELETE ON platform_compute_resources
BEGIN
    DELETE FROM platform_compute_search WHERE rowid=OLD.rowid;
END;
