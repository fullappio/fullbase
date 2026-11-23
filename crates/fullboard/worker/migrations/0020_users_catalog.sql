ALTER TABLE platform_users ADD COLUMN source_sequence INTEGER CHECK (source_sequence > 0);
ALTER TABLE platform_users ADD COLUMN security_mutation_id TEXT;

UPDATE platform_users SET source_sequence = rowid;
CREATE INDEX platform_users_sequence ON platform_users (project_id, source_sequence, id);
CREATE UNIQUE INDEX platform_users_phone ON platform_users (project_id, json_extract(account_profile, '$.phone'))
    WHERE nullif(json_extract(account_profile, '$.phone'), '') IS NOT NULL;

CREATE TABLE platform_user_sequences (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects (id) ON DELETE CASCADE,
    high_water INTEGER NOT NULL CHECK (high_water > 0)
) STRICT;

INSERT INTO platform_user_sequences (project_id, high_water)
SELECT project_id, max(source_sequence) FROM platform_users GROUP BY project_id;

CREATE TRIGGER platform_users_assign_sequence
AFTER INSERT ON platform_users
BEGIN
    INSERT INTO platform_user_sequences (project_id, high_water)
    VALUES (NEW.project_id, coalesce(NEW.source_sequence, 1))
    ON CONFLICT (project_id) DO UPDATE SET high_water = CASE
        WHEN NEW.source_sequence IS NULL THEN platform_user_sequences.high_water + 1
        ELSE max(platform_user_sequences.high_water, excluded.high_water)
    END;

    UPDATE platform_users
    SET source_sequence = (SELECT high_water FROM platform_user_sequences WHERE project_id = NEW.project_id)
    WHERE project_id = NEW.project_id AND id = NEW.id AND NEW.source_sequence IS NULL;
END;

CREATE TRIGGER platform_users_advance_sequence
AFTER UPDATE OF source_sequence ON platform_users
WHEN NEW.source_sequence > coalesce(OLD.source_sequence, 0)
BEGIN
    UPDATE platform_user_sequences SET high_water = NEW.source_sequence
    WHERE project_id = NEW.project_id AND high_water < NEW.source_sequence;
END;

CREATE VIRTUAL TABLE platform_users_search USING fts5(
    terms,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE VIEW platform_users_search_terms AS
SELECT rowid, id || ' ' || coalesce(email, '') || ' ' ||
       coalesce(json_extract(account_profile, '$.phone'), '') || ' ' ||
       coalesce(json_extract(account_profile, '$.name'), '') AS terms
FROM platform_users;

INSERT INTO platform_users_search (rowid, terms) SELECT rowid, terms FROM platform_users_search_terms;

CREATE TRIGGER platform_users_search_insert AFTER INSERT ON platform_users
BEGIN
    INSERT INTO platform_users_search (rowid, terms)
    SELECT rowid, terms FROM platform_users_search_terms WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_users_search_update AFTER UPDATE OF email, account_profile ON platform_users
WHEN OLD.email IS NOT NEW.email
     OR json_extract(OLD.account_profile, '$.name') IS NOT json_extract(NEW.account_profile, '$.name')
     OR json_extract(OLD.account_profile, '$.phone') IS NOT json_extract(NEW.account_profile, '$.phone')
BEGIN
    UPDATE platform_users_search
    SET terms = (SELECT terms FROM platform_users_search_terms WHERE rowid = NEW.rowid)
    WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_users_search_delete AFTER DELETE ON platform_users
BEGIN
    DELETE FROM platform_users_search WHERE rowid = OLD.rowid;
END;
