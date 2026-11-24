-- Full-text index for record `search` / `notSearch` filters.
--
-- The reference keeps one FTS table per declared fulltext index because each
-- collection has its own physical table. D1 stores every project's records in
-- `platform_data_records`, so this runtime keeps one shared FTS5 table with one
-- row per (record, fulltext attribute). The query compiler scopes a search to
-- the attribute named in the filter and to the index that declares it.
--
-- Triggers derive the terms from the collection schema, so a fulltext index
-- created after the records backfills automatically and an index deleted or
-- renamed drops only the terms it owned.
CREATE VIRTUAL TABLE platform_record_search USING fts5(
    project_id UNINDEXED,
    database_id UNINDEXED,
    collection_id UNINDEXED,
    record_id UNINDEXED,
    attribute UNINDEXED,
    terms,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Backfill the records that already exist.
INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
       CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT)
FROM platform_data_records r
JOIN (
    SELECT DISTINCT s.project_id, s.database_id, s.collection_id, attr.value
    FROM platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
) attr
  ON (attr.project_id, attr.database_id, attr.collection_id)
   = (r.project_id, r.database_id, r.collection_id)
WHERE json_type(r.response, '$."' || attr.value || '"') = 'text'
  AND json_extract(r.response, '$."' || attr.value || '"') <> '';

CREATE TRIGGER platform_record_search_insert
AFTER INSERT ON platform_data_records
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id;

    INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
    SELECT NEW.project_id, NEW.database_id, NEW.collection_id, NEW.id, attr.value,
           CAST(json_extract(NEW.response, '$."' || attr.value || '"') AS TEXT)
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
END;

CREATE TRIGGER platform_record_search_update
AFTER UPDATE OF response ON platform_data_records
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id AND record_id = NEW.id;

    INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
    SELECT NEW.project_id, NEW.database_id, NEW.collection_id, NEW.id, attr.value,
           CAST(json_extract(NEW.response, '$."' || attr.value || '"') AS TEXT)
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
END;

CREATE TRIGGER platform_record_search_delete
AFTER DELETE ON platform_data_records
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = OLD.project_id AND database_id = OLD.database_id
      AND collection_id = OLD.collection_id AND record_id = OLD.id;
END;

-- Adding a fulltext index backfills its collection.
CREATE TRIGGER platform_record_search_index_insert
AFTER INSERT ON platform_collection_schema
WHEN NEW.kind = 'index' AND json_extract(NEW.definition, '$.type') = 'fulltext'
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id;

    INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
    SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
           CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT)
    FROM platform_data_records r,
         platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE r.project_id = NEW.project_id AND r.database_id = NEW.database_id
      AND r.collection_id = NEW.collection_id
      AND s.project_id = NEW.project_id AND s.database_id = NEW.database_id
      AND s.collection_id = NEW.collection_id
      AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND json_type(r.response, '$."' || attr.value || '"') = 'text'
      AND json_extract(r.response, '$."' || attr.value || '"') <> ''
    GROUP BY r.id, attr.value;
END;

-- Deleting (or renaming) a fulltext index rebuilds the remaining terms.
CREATE TRIGGER platform_record_search_index_delete
AFTER DELETE ON platform_collection_schema
WHEN OLD.kind = 'index' AND json_extract(OLD.definition, '$.type') = 'fulltext'
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = OLD.project_id AND database_id = OLD.database_id
      AND collection_id = OLD.collection_id;

    INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
    SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
           CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT)
    FROM platform_data_records r,
         platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE r.project_id = OLD.project_id AND r.database_id = OLD.database_id
      AND r.collection_id = OLD.collection_id
      AND s.project_id = OLD.project_id AND s.database_id = OLD.database_id
      AND s.collection_id = OLD.collection_id
      AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND json_type(r.response, '$."' || attr.value || '"') = 'text'
      AND json_extract(r.response, '$."' || attr.value || '"') <> ''
    GROUP BY r.id, attr.value;
END;

CREATE TRIGGER platform_record_search_index_update
AFTER UPDATE OF definition ON platform_collection_schema
WHEN (NEW.kind = 'index' AND json_extract(NEW.definition, '$.type') = 'fulltext')
  OR (OLD.kind = 'index' AND json_extract(OLD.definition, '$.type') = 'fulltext')
BEGIN
    DELETE FROM platform_record_search
    WHERE project_id = NEW.project_id AND database_id = NEW.database_id
      AND collection_id = NEW.collection_id;

    INSERT INTO platform_record_search (project_id, database_id, collection_id, record_id, attribute, terms)
    SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
           CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT)
    FROM platform_data_records r,
         platform_collection_schema s,
         json_each(json_extract(s.definition, '$.attributes')) attr
    WHERE r.project_id = NEW.project_id AND r.database_id = NEW.database_id
      AND r.collection_id = NEW.collection_id
      AND s.project_id = NEW.project_id AND s.database_id = NEW.database_id
      AND s.collection_id = NEW.collection_id
      AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'fulltext'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND json_type(r.response, '$."' || attr.value || '"') = 'text'
      AND json_extract(r.response, '$."' || attr.value || '"') <> ''
    GROUP BY r.id, attr.value;
END;