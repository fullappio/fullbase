ALTER TABLE platform_messaging_provider_catalog ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

CREATE TABLE platform_messaging_provider_sequences (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects (id) ON DELETE CASCADE,
    high_water INTEGER NOT NULL CHECK (high_water > 0)
) STRICT;

INSERT INTO platform_messaging_provider_sequences (project_id, high_water)
SELECT project_id, max(sequence) FROM platform_messaging_provider_catalog GROUP BY project_id;

CREATE VIRTUAL TABLE platform_messaging_provider_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');
INSERT INTO platform_messaging_provider_search (rowid, terms)
SELECT rowid, id || ' ' || name || ' ' || provider || ' ' || channel FROM platform_messaging_provider_catalog;

CREATE TRIGGER platform_messaging_provider_insert AFTER INSERT ON platform_messaging_provider_catalog
BEGIN
    INSERT INTO platform_messaging_provider_sequences VALUES (NEW.project_id, NEW.sequence)
    ON CONFLICT (project_id) DO UPDATE SET high_water=max(high_water, excluded.high_water);
    INSERT INTO platform_messaging_provider_search (rowid, terms)
    VALUES (NEW.rowid, NEW.id || ' ' || NEW.name || ' ' || NEW.provider || ' ' || NEW.channel);
END;

CREATE TRIGGER platform_messaging_provider_update AFTER UPDATE OF name, provider, channel, sequence ON platform_messaging_provider_catalog
BEGIN
    UPDATE platform_messaging_provider_sequences SET high_water=max(high_water, NEW.sequence) WHERE project_id=NEW.project_id;
    UPDATE platform_messaging_provider_search
    SET terms=NEW.id || ' ' || NEW.name || ' ' || NEW.provider || ' ' || NEW.channel WHERE rowid=NEW.rowid;
END;

CREATE TRIGGER platform_messaging_provider_delete AFTER DELETE ON platform_messaging_provider_catalog
BEGIN
    DELETE FROM platform_messaging_provider_search WHERE rowid=OLD.rowid;
END;
