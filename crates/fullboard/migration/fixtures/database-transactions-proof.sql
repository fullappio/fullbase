-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT coalesce(database_type,'legacy') AS family,owner_id,status,operations,failure
FROM platform_transactions WHERE project_id='parity-bulk-red'
ORDER BY family,owner_id,status,operations;

SELECT database_id,collection_id,record_id,position,action
FROM platform_transaction_operations WHERE project_id='parity-bulk-red' ORDER BY position;

SELECT database_id,id,source_sequence,json_extract(response,'$."$permissions"') AS permissions
FROM platform_data_records WHERE project_id='parity-bulk-red' ORDER BY database_id,id;

SELECT o.event,o.audit_event,
       json_extract(o.payload,'$."$id"') AS id,
       a.resource_version IS NOT NULL AS acl_snapshot
FROM platform_outbox o LEFT JOIN platform_realtime_acl a ON a.outbox_id=o.id
WHERE o.project_id='parity-bulk-red' ORDER BY o.id;
