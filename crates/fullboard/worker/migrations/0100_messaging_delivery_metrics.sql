ALTER TABLE platform_messaging_messages ADD COLUMN provider_terms TEXT NOT NULL DEFAULT '';

DROP TRIGGER platform_messaging_messages_insert;
CREATE TRIGGER platform_messaging_messages_insert AFTER INSERT ON platform_messaging_messages
BEGIN
    INSERT INTO platform_messaging_message_sequences VALUES (NEW.project_id, coalesce(NEW.sequence,1))
    ON CONFLICT (project_id) DO UPDATE SET high_water=
        CASE WHEN NEW.sequence IS NULL THEN high_water+1 ELSE max(high_water,excluded.high_water) END;
    UPDATE platform_messaging_messages SET sequence=(
        SELECT high_water FROM platform_messaging_message_sequences WHERE project_id=NEW.project_id
    ) WHERE rowid=NEW.rowid AND NEW.sequence IS NULL;
    INSERT INTO platform_messaging_message_search (rowid,terms)
    VALUES (NEW.rowid,NEW.search_terms || ' ' || NEW.provider_terms);
END;

DROP TRIGGER platform_messaging_messages_search;
CREATE TRIGGER platform_messaging_messages_search
AFTER UPDATE OF status, data, description, provider_type, provider_terms ON platform_messaging_messages
WHEN NEW.search_terms IS NOT OLD.search_terms OR NEW.provider_terms IS NOT OLD.provider_terms
BEGIN
    UPDATE platform_messaging_message_search
    SET terms=NEW.search_terms || ' ' || NEW.provider_terms WHERE rowid=NEW.rowid;
END;

UPDATE platform_messaging_message_search
SET terms=(
    SELECT m.search_terms || ' ' || m.provider_terms
    FROM platform_messaging_messages m WHERE m.rowid=platform_messaging_message_search.rowid
)
WHERE rowid IN (SELECT rowid FROM platform_messaging_messages);