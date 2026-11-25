-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_type,status,count(*) AS transactions,sum(operations) AS logical_operations
FROM platform_transactions
WHERE operation_batch_token IS NULL
GROUP BY project_id,database_type,status
ORDER BY project_id,database_type,status;

SELECT count(*) AS private_headers FROM platform_transactions WHERE operation_batch_token IS NOT NULL;
SELECT count(*) AS journal_rows FROM platform_transaction_operations;
SELECT count(*) AS staged_inputs FROM platform_transaction_upsert_inputs;

SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       json_extract(response,'$.metadata.label') AS label,json_extract(response,'$.count') AS counter,
       json_extract(response,'$."$permissions"') AS permissions
FROM platform_data_records
WHERE collection_id='bulk-items'
ORDER BY project_id,database_id,id;

SELECT substr(audit_event,instr(audit_event,'.')+1) AS action,count(*) AS events,
       count(DISTINCT transaction_token) AS emitting_transactions
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
GROUP BY action ORDER BY action;
