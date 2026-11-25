-- Prerequisite: apply the full Worker migration set and seed the matching parity projects/collections first; this is input state, not a standalone proof.
INSERT INTO platform_transactions(project_id,id,database_type,owner_id,status,operations,created_at,updated_at,expires_at_ms)
VALUES('parity-bulk-red','parity-txn-legacy-bulk-existing',NULL,NULL,'pending',1,
       '2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',4070908800000);

INSERT INTO platform_transaction_operations(project_id,transaction_id,position,token,database_id,collection_id,
       record_id,database_type,schema_revision,action,payload)
SELECT c.project_id,'parity-txn-legacy-bulk-existing',1,'historical-bulk-create-token',c.database_id,c.id,
       'bulk-create-historical','legacy',coalesce(c.source_sequence,c.rowid)||':'||c.schema_revision,'create',
       '{"$id":"bulk-create-historical","$databaseId":"bulk-legacy","$collectionId":"bulk-items","$permissions":["read(\"any\")"],"tag":"historical"}'
FROM platform_collection_catalog c
WHERE (c.project_id,c.database_id,c.id)=('parity-bulk-red','bulk-legacy','bulk-items');
