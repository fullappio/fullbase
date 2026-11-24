-- M-01: replace the shared FTS table whose tenant/record columns were
-- UNINDEXED. Every record write scanned the whole FTS table to delete the
-- previous terms, and a collection delete was quadratic. Schema changes also
-- rebuilt an entire collection inside one trigger.
--
-- The new shape is a normal mapping table with an integer primary key and a
-- unique tenant tuple, and an external-content FTS5 table keyed only by that
-- integer. Record triggers look the mapping up through the unique index and
-- delete/insert the FTS row by rowid. Fulltext backfill moves to the schema
-- job pipeline (0132 queues one job per existing fulltext index; the job
-- processes bounded batches and re-announces itself until settled).

DROP TRIGGER IF EXISTS platform_record_search_insert;
DROP TRIGGER IF EXISTS platform_record_search_update;
DROP TRIGGER IF EXISTS platform_record_search_delete;
DROP TRIGGER IF EXISTS platform_record_search_index_insert;
DROP TRIGGER IF EXISTS platform_record_search_index_delete;
DROP TRIGGER IF EXISTS platform_record_search_index_update;

ALTER TABLE platform_record_search RENAME TO platform_record_search_legacy;

CREATE TABLE platform_record_search_index (
    search_rowid INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    attribute TEXT NOT NULL,
    terms TEXT NOT NULL,
    -- 0 while a schema-job backfill has inserted the row but not yet indexed it.
    indexed INTEGER NOT NULL DEFAULT 1 CHECK (indexed IN (0, 1)),
    UNIQUE (project_id, database_id, collection_id, record_id, attribute)
) STRICT;

-- Record deletes seek by the first four columns; collection deletion uses the
-- same prefix. The unique tuple covers insert/update lookups.
CREATE INDEX platform_record_search_collection
    ON platform_record_search_index (project_id, database_id, collection_id, record_id);

CREATE VIRTUAL TABLE platform_record_search USING fts5(
    terms,
    content = 'platform_record_search_index',
    content_rowid = 'search_rowid',
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Carry the terms already indexed by 0103. The legacy table is contentful, so
-- its columns are readable. Existing rows are already indexed.
INSERT OR IGNORE INTO platform_record_search_index
    (project_id, database_id, collection_id, record_id, attribute, terms, indexed)
SELECT project_id, database_id, collection_id, record_id, attribute, terms, 1
FROM platform_record_search_legacy
WHERE terms <> '';

INSERT INTO platform_record_search (rowid, terms)
SELECT search_rowid, terms FROM platform_record_search_index WHERE indexed = 1;

DROP TABLE platform_record_search_legacy;

CREATE TRIGGER platform_record_search_insert
AFTER INSERT ON platform_data_records
BEGIN
    INSERT INTO platform_record_search (platform_record_search, rowid, terms)
    SELECT 'delete', search_rowid, terms
    FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id AND indexed = 1;

    DELETE FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id;

    INSERT INTO platform_record_search_index
        (project_id, database_id, collection_id, record_id, attribute, terms, indexed)
    SELECT NEW.project_id, NEW.database_id, NEW.collection_id, NEW.id, attr.value,
           CAST(json_extract(NEW.response, '$."' || attr.value || '"') AS TEXT), 1
    FROM platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE s.project_id = NEW.project_id AND s.database_id = NEW.database_id
      AND s.collection_id = NEW.collection_id
      AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND json_type(NEW.response, '$."' || attr.value || '"') = 'text'
      AND json_extract(NEW.response, '$."' || attr.value || '"') <> ''
    GROUP BY attr.value;

    INSERT INTO platform_record_search (rowid, terms)
    SELECT search_rowid, terms
    FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id AND indexed = 1;
END;

CREATE TRIGGER platform_record_search_update
AFTER UPDATE OF response ON platform_data_records
BEGIN
    INSERT INTO platform_record_search (platform_record_search, rowid, terms)
    SELECT 'delete', search_rowid, terms
    FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id AND indexed = 1;

    DELETE FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id;

    INSERT INTO platform_record_search_index
        (project_id, database_id, collection_id, record_id, attribute, terms, indexed)
    SELECT NEW.project_id, NEW.database_id, NEW.collection_id, NEW.id, attr.value,
           CAST(json_extract(NEW.response, '$."' || attr.value || '"') AS TEXT), 1
    FROM platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE s.project_id = NEW.project_id AND s.database_id = NEW.database_id
      AND s.collection_id = NEW.collection_id
      AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND json_type(NEW.response, '$."' || attr.value || '"') = 'text'
      AND json_extract(NEW.response, '$."' || attr.value || '"') <> ''
    GROUP BY attr.value;

    INSERT INTO platform_record_search (rowid, terms)
    SELECT search_rowid, terms
    FROM platform_record_search_index
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id AND indexed = 1;
END;

CREATE TRIGGER platform_record_search_delete
AFTER DELETE ON platform_data_records
BEGIN
    INSERT INTO platform_record_search (platform_record_search, rowid, terms)
    SELECT 'delete', search_rowid, terms
    FROM platform_record_search_index
    WHERE project_id = OLD.project_id AND database_id = OLD.database_id
      AND collection_id = OLD.collection_id AND record_id = OLD.id AND indexed = 1;

    DELETE FROM platform_record_search_index
    WHERE project_id = OLD.project_id AND database_id = OLD.database_id
      AND collection_id = OLD.collection_id AND record_id = OLD.id;
END;

-- Existing fulltext indexes get a resumable schema job. The job keeps the
-- index processing until every record is mapped and indexed. The scheduler's
-- publish_schema_pending() republishes the job until it deletes itself.
INSERT INTO platform_schema_jobs
    (id, project_id, database_id, collection_id, kind, key, action, tables, queued_at)
SELECT lower(hex(randomblob(16))), s.project_id, s.database_id, s.collection_id,
       'index', s.key, 'create',
       CASE WHEN d.type = 'tablesdb' THEN 1 ELSE 0 END,
       strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM platform_collection_schema s
JOIN platform_database_catalog d
  ON d.project_id = s.project_id AND d.id = s.database_id
WHERE s.kind = 'index'
  AND json_extract(s.definition, '$.type') = 'fulltext'
  AND NOT EXISTS (
      SELECT 1 FROM platform_schema_jobs j
      WHERE j.project_id = s.project_id AND j.database_id = s.database_id
        AND j.collection_id = s.collection_id AND j.kind = 'index'
        AND j.key = s.key AND j.action = 'create');

UPDATE platform_collection_schema
SET mutation_token = (
        SELECT j.id FROM platform_schema_jobs j
        WHERE j.project_id = platform_collection_schema.project_id
          AND j.database_id = platform_collection_schema.database_id
          AND j.collection_id = platform_collection_schema.collection_id
          AND j.kind = 'index' AND j.key = platform_collection_schema.key
          AND j.action = 'create'),
    definition = json_set(definition, '$.status', 'processing')
WHERE kind = 'index'
  AND json_extract(definition, '$.type') = 'fulltext'
  AND mutation_token IS NULL;