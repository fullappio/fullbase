ALTER TABLE platform_database_catalog ADD COLUMN mutation_token TEXT;
ALTER TABLE platform_collection_catalog ADD COLUMN mutation_token TEXT;
ALTER TABLE platform_collection_schema ADD COLUMN validation TEXT
    CHECK (validation IS NULL OR (json_valid(validation) AND json_type(validation) = 'object'));

-- An empty database_id counts database definitions. Other values count the
-- collections of a single database. Deleting a definition keeps its sequence.
CREATE TABLE platform_catalog_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    database_id TEXT NOT NULL,
    last_sequence INTEGER NOT NULL,
    PRIMARY KEY (project_id, database_id)
) STRICT;

INSERT INTO platform_catalog_sequences (project_id, database_id, last_sequence)
SELECT project_id, '', max(coalesce(source_sequence, rowid)) FROM platform_database_catalog GROUP BY project_id
UNION ALL
SELECT project_id, database_id, max(coalesce(source_sequence, rowid))
FROM platform_collection_catalog GROUP BY project_id, database_id;

CREATE TRIGGER platform_database_sequence_on_insert
AFTER INSERT ON platform_database_catalog
BEGIN
    INSERT INTO platform_catalog_sequences (project_id, database_id, last_sequence)
    VALUES (NEW.project_id, '', coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id) DO UPDATE SET last_sequence = max(last_sequence, excluded.last_sequence);
END;

CREATE TRIGGER platform_database_sequence_on_import_update
AFTER UPDATE OF source_sequence ON platform_database_catalog
BEGIN
    INSERT INTO platform_catalog_sequences (project_id, database_id, last_sequence)
    VALUES (NEW.project_id, '', coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id) DO UPDATE SET last_sequence = max(last_sequence, excluded.last_sequence);
END;

CREATE TRIGGER platform_collection_sequence_on_insert
AFTER INSERT ON platform_collection_catalog
BEGIN
    INSERT INTO platform_catalog_sequences (project_id, database_id, last_sequence)
    VALUES (NEW.project_id, NEW.database_id, coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id) DO UPDATE SET last_sequence = max(last_sequence, excluded.last_sequence);
END;

CREATE TRIGGER platform_collection_sequence_on_import_update
AFTER UPDATE OF source_sequence ON platform_collection_catalog
BEGIN
    INSERT INTO platform_catalog_sequences (project_id, database_id, last_sequence)
    VALUES (NEW.project_id, NEW.database_id, coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id) DO UPDATE SET last_sequence = max(last_sequence, excluded.last_sequence);
END;
