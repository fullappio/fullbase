ALTER TABLE platform_transaction_operations ADD COLUMN operator_patch INTEGER NOT NULL DEFAULT 0
    CHECK(operator_patch IN (0,1));

-- An operator resolves against a private copy of the journal. A mutation to
-- any collection or database read by that copy invalidates its conclusions.
CREATE TABLE platform_transaction_operator_fences (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    changed INTEGER NOT NULL DEFAULT 0 CHECK(changed IN (0,1)),
    PRIMARY KEY(project_id,transaction_id,database_id,collection_id),
    FOREIGN KEY(project_id,transaction_id) REFERENCES platform_transactions(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_transaction_operator_scope
    ON platform_transaction_operator_fences(project_id,database_id,collection_id) WHERE changed=0;

CREATE TRIGGER platform_transaction_operator_record_insert
AFTER INSERT ON platform_data_records
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id,collection_id)=(NEW.project_id,NEW.database_id,NEW.collection_id);
END;

CREATE TRIGGER platform_transaction_operator_record_update
AFTER UPDATE ON platform_data_records
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND ((project_id,database_id,collection_id)=(NEW.project_id,NEW.database_id,NEW.collection_id) OR
         (project_id,database_id,collection_id)=(OLD.project_id,OLD.database_id,OLD.collection_id));
END;

CREATE TRIGGER platform_transaction_operator_record_delete
AFTER DELETE ON platform_data_records
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id,collection_id)=(OLD.project_id,OLD.database_id,OLD.collection_id);
END;

CREATE TRIGGER platform_transaction_operator_collection_insert
AFTER INSERT ON platform_collection_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id,collection_id)=(NEW.project_id,NEW.database_id,NEW.id);
END;

CREATE TRIGGER platform_transaction_operator_collection_update
AFTER UPDATE ON platform_collection_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND ((project_id,database_id,collection_id)=(NEW.project_id,NEW.database_id,NEW.id) OR
         (project_id,database_id,collection_id)=(OLD.project_id,OLD.database_id,OLD.id));
END;

CREATE TRIGGER platform_transaction_operator_collection_delete
AFTER DELETE ON platform_collection_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id,collection_id)=(OLD.project_id,OLD.database_id,OLD.id);
END;

CREATE TRIGGER platform_transaction_operator_database_insert
AFTER INSERT ON platform_database_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id)=(NEW.project_id,NEW.id);
END;

CREATE TRIGGER platform_transaction_operator_database_update
AFTER UPDATE ON platform_database_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND ((project_id,database_id)=(NEW.project_id,NEW.id) OR
         (project_id,database_id)=(OLD.project_id,OLD.id));
END;

CREATE TRIGGER platform_transaction_operator_database_delete
AFTER DELETE ON platform_database_catalog
BEGIN
    UPDATE platform_transaction_operator_fences SET changed=1
    WHERE changed=0 AND (project_id,database_id)=(OLD.project_id,OLD.id);
END;
