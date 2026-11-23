CREATE TABLE platform_messaging_messages (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    provider_type TEXT NOT NULL CHECK (provider_type IN ('email','sms','push')),
    status TEXT NOT NULL CHECK (status IN ('draft','scheduled','processing','sent','failed')),
    data TEXT NOT NULL CHECK (json_type(data) IN ('object','array')),
    topics TEXT NOT NULL DEFAULT '[]' CHECK (json_type(topics)='array'),
    users TEXT NOT NULL DEFAULT '[]' CHECK (json_type(users)='array'),
    targets TEXT NOT NULL DEFAULT '[]' CHECK (json_type(targets)='array'),
    scheduled_at TEXT,
    scheduled_at_ms INTEGER,
    schedule_id TEXT,
    schedule_internal_id TEXT,
    delivered_at TEXT,
    delivered_total INTEGER NOT NULL DEFAULT 0 CHECK (delivered_total >= 0),
    delivery_errors TEXT CHECK (delivery_errors IS NULL OR json_type(delivery_errors)='array'),
    description TEXT,
    revision INTEGER NOT NULL DEFAULT 0,
    search_terms TEXT GENERATED ALWAYS AS (
        id || ' ' || coalesce(description,'') || ' ' || status || ' ' || provider_type || ' ' ||
        coalesce(CASE provider_type WHEN 'email' THEN json_extract(data,'$.subject')
            WHEN 'sms' THEN json_extract(data,'$.content') ELSE json_extract(data,'$.title') END,'')
    ) VIRTUAL,
    CHECK ((scheduled_at IS NULL)=(scheduled_at_ms IS NULL)),
    PRIMARY KEY (project_id,id),
    UNIQUE (project_id,sequence)
) STRICT;

CREATE TABLE platform_messaging_message_sequences (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects (id) ON DELETE CASCADE,
    high_water INTEGER NOT NULL CHECK (high_water > 0)
) STRICT;

CREATE INDEX platform_messaging_messages_due
    ON platform_messaging_messages (scheduled_at_ms,project_id,sequence)
    WHERE status='scheduled' AND scheduled_at_ms IS NOT NULL;

CREATE VIRTUAL TABLE platform_messaging_message_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');

CREATE TRIGGER platform_messaging_messages_insert AFTER INSERT ON platform_messaging_messages
BEGIN
    INSERT INTO platform_messaging_message_sequences VALUES (NEW.project_id, coalesce(NEW.sequence,1))
    ON CONFLICT (project_id) DO UPDATE SET high_water=
        CASE WHEN NEW.sequence IS NULL THEN high_water+1 ELSE max(high_water,excluded.high_water) END;
    UPDATE platform_messaging_messages SET sequence=(
        SELECT high_water FROM platform_messaging_message_sequences WHERE project_id=NEW.project_id
    ) WHERE rowid=NEW.rowid AND NEW.sequence IS NULL;
    INSERT INTO platform_messaging_message_search (rowid,terms) VALUES (NEW.rowid,NEW.search_terms);
END;

CREATE TRIGGER platform_messaging_messages_sequence AFTER UPDATE OF sequence ON platform_messaging_messages
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_messaging_message_sequences
    SET high_water=max(high_water,NEW.sequence) WHERE project_id=NEW.project_id;
END;

CREATE TRIGGER platform_messaging_messages_search AFTER UPDATE OF status, data, description, provider_type ON platform_messaging_messages
WHEN NEW.search_terms IS NOT OLD.search_terms
BEGIN
    UPDATE platform_messaging_message_search SET terms=NEW.search_terms WHERE rowid=NEW.rowid;
END;

CREATE TRIGGER platform_messaging_messages_delete AFTER DELETE ON platform_messaging_messages
BEGIN
    DELETE FROM platform_messaging_message_search WHERE rowid=OLD.rowid;
END;
