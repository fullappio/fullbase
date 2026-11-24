-- Rebuild `platform_record_relations` with the integrity constraints the edge
-- table always needed. 0093 created it without `STRICT`, without a project,
-- collection or record foreign key and without a cascade, so a project or
-- collection delete could leave edges behind and a relation could name a
-- record that never existed (or lived in another project).
--
-- The table is still a junction index for `manyToMany` relations only: scalar
-- relationship keys live in `platform_data_records.response`. Its eight-column
-- primary key is unchanged, so every relation read keeps the same order.
--
-- Existing rows are copied first. An edge that cannot satisfy the new foreign
-- keys (orphaned by a project/collection/record delete, or dangling from the
-- old permissive write path) is dropped: keeping it would make the migration
-- fail and would preserve exactly the inconsistency this rebuild removes.
-- `created_at` is carried over unchanged.

DROP TABLE IF EXISTS platform_record_relations_integrity;

CREATE TABLE platform_record_relations_integrity (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    parent_collection_id TEXT NOT NULL,
    parent_key TEXT NOT NULL,
    parent_id TEXT NOT NULL,
    child_collection_id TEXT NOT NULL,
    child_key TEXT NOT NULL,
    child_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, database_id, parent_collection_id, parent_key, parent_id,
                 child_collection_id, child_key, child_id),
    FOREIGN KEY (project_id)
        REFERENCES platform_projects (id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, database_id, parent_collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, database_id, child_collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, database_id, parent_collection_id, parent_id)
        REFERENCES platform_data_records (project_id, database_id, collection_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, database_id, child_collection_id, child_id)
        REFERENCES platform_data_records (project_id, database_id, collection_id, id) ON DELETE CASCADE
) STRICT;

INSERT INTO platform_record_relations_integrity
    (project_id, database_id, parent_collection_id, parent_key, parent_id,
     child_collection_id, child_key, child_id, created_at)
SELECT relation.project_id, relation.database_id,
       relation.parent_collection_id, relation.parent_key, relation.parent_id,
       relation.child_collection_id, relation.child_key, relation.child_id,
       relation.created_at
FROM platform_record_relations AS relation
WHERE EXISTS (
        SELECT 1 FROM platform_projects AS project
        WHERE project.id = relation.project_id)
  AND EXISTS (
        SELECT 1 FROM platform_collection_catalog AS parent_collection
        WHERE parent_collection.project_id = relation.project_id
          AND parent_collection.database_id = relation.database_id
          AND parent_collection.id = relation.parent_collection_id)
  AND EXISTS (
        SELECT 1 FROM platform_collection_catalog AS child_collection
        WHERE child_collection.project_id = relation.project_id
          AND child_collection.database_id = relation.database_id
          AND child_collection.id = relation.child_collection_id)
  AND EXISTS (
        SELECT 1 FROM platform_data_records AS parent_record
        WHERE parent_record.project_id = relation.project_id
          AND parent_record.database_id = relation.database_id
          AND parent_record.collection_id = relation.parent_collection_id
          AND parent_record.id = relation.parent_id)
  AND EXISTS (
        SELECT 1 FROM platform_data_records AS child_record
        WHERE child_record.project_id = relation.project_id
          AND child_record.database_id = relation.database_id
          AND child_record.collection_id = relation.child_collection_id
          AND child_record.id = relation.child_id);

DROP INDEX IF EXISTS platform_record_relations_child;
DROP TABLE platform_record_relations;
ALTER TABLE platform_record_relations_integrity RENAME TO platform_record_relations;

-- The primary key covers the parent-side read (`project, database, parent
-- collection, parent key, parent id`). The child-side read keeps its original
-- index. The two record indexes exist for the foreign-key cascades: the key
-- columns of a foreign key are not a prefix of either read index, so SQLite
-- would otherwise scan the whole edge table for every deleted record.
CREATE INDEX platform_record_relations_child
    ON platform_record_relations (project_id, database_id, child_collection_id, child_key, child_id);

CREATE INDEX platform_record_relations_parent_record
    ON platform_record_relations (project_id, database_id, parent_collection_id, parent_id);

CREATE INDEX platform_record_relations_child_record
    ON platform_record_relations (project_id, database_id, child_collection_id, child_id);