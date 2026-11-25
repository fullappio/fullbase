-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       json_extract(response,'$.metadata.label') AS label,json_extract(response,'$.phase') AS phase,
       json_extract(response,'$."$permissions"') AS permissions
FROM platform_data_records
WHERE collection_id='bulk-items'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS logical_operations
FROM platform_transactions WHERE project_id='parity-bulk-red'
GROUP BY status ORDER BY status;

SELECT resolution,count(*) AS journal_rows
FROM platform_transaction_operations WHERE project_id='parity-bulk-red'
GROUP BY resolution ORDER BY resolution;

SELECT count(*) AS retained_inputs,count(DISTINCT i.transaction_id) AS failed_transactions
FROM platform_transaction_upsert_inputs i
JOIN platform_transactions t ON (t.project_id,t.id)=(i.project_id,i.transaction_id)
WHERE i.project_id='parity-bulk-red' AND t.status='failed';

SELECT substr(audit_event,instr(audit_event,'.')+1) AS action,count(*) AS events,
       sum(json_extract(payload,'$."$id"')='batch-unchanged') AS unchanged_events
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
GROUP BY action ORDER BY action;

SELECT audit_event,json_extract(payload,'$.tag') AS tag,transaction_position
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
  AND json_extract(payload,'$."$id"')='batch-new' AND json_extract(payload,'$."$databaseId"')='bulk-legacy'
ORDER BY id;
