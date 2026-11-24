-- A relationship value that names a record of another project, another
-- collection, or no record at all must be reported as the reference
-- `400 relationship_value_invalid`, not as a raw foreign-key failure.
--
-- The foreign keys added by 0131 already reject the row. These BEFORE INSERT
-- triggers run first and raise a message the record write path maps back to
-- the reference error. Nested documents are inserted earlier in the same D1
-- batch, so the checks see them through the parent/child foreign keys.
CREATE TRIGGER platform_record_relations_parent_exists
BEFORE INSERT ON platform_record_relations
WHEN NOT EXISTS (
    SELECT 1 FROM platform_data_records
    WHERE project_id = NEW.project_id
      AND database_id = NEW.database_id
      AND collection_id = NEW.parent_collection_id
      AND id = NEW.parent_id
)
BEGIN
    SELECT RAISE(ABORT, 'relationship_value_invalid');
END;

CREATE TRIGGER platform_record_relations_child_exists
BEFORE INSERT ON platform_record_relations
WHEN NOT EXISTS (
    SELECT 1 FROM platform_data_records
    WHERE project_id = NEW.project_id
      AND database_id = NEW.database_id
      AND collection_id = NEW.child_collection_id
      AND id = NEW.child_id
)
BEGIN
    SELECT RAISE(ABORT, 'relationship_value_invalid');
END;