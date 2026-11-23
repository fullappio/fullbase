ALTER TABLE platform_database_catalog ADD COLUMN source_sequence INTEGER;

CREATE INDEX platform_database_catalog_order
ON platform_database_catalog (project_id, source_sequence, id);
