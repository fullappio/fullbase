ALTER TABLE platform_data_records ADD COLUMN mutation_token TEXT;

CREATE TABLE platform_record_sequences (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    last_sequence INTEGER NOT NULL,
    PRIMARY KEY (project_id, database_id, collection_id),
    FOREIGN KEY (project_id, database_id, collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE
) STRICT;

INSERT INTO platform_record_sequences (project_id, database_id, collection_id, last_sequence)
SELECT project_id, database_id, collection_id, max(coalesce(source_sequence, rowid))
FROM platform_data_records
GROUP BY project_id, database_id, collection_id;

CREATE TRIGGER platform_record_sequence_on_insert
AFTER INSERT ON platform_data_records
BEGIN
    INSERT INTO platform_record_sequences (project_id, database_id, collection_id, last_sequence)
    VALUES (NEW.project_id, NEW.database_id, NEW.collection_id, coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id, collection_id) DO UPDATE
    SET last_sequence = max(last_sequence, excluded.last_sequence);
END;

CREATE TRIGGER platform_record_sequence_on_import_update
AFTER UPDATE OF source_sequence ON platform_data_records
BEGIN
    INSERT INTO platform_record_sequences (project_id, database_id, collection_id, last_sequence)
    VALUES (NEW.project_id, NEW.database_id, NEW.collection_id, coalesce(NEW.source_sequence, NEW.rowid))
    ON CONFLICT (project_id, database_id, collection_id) DO UPDATE
    SET last_sequence = max(last_sequence, excluded.last_sequence);
END;
