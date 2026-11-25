-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       response -> '$.count' AS counter,response -> '$.wide' AS wide,response -> '$.level' AS level
FROM platform_data_records
WHERE collection_id='numeric-items'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status ORDER BY status;

SELECT t.status,o.resolution,o.action,count(*) AS journal_rows,count(n.position) AS numeric_specs
FROM platform_transaction_operations o JOIN platform_transactions t
  ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_numeric_specs n
  ON (n.project_id,n.transaction_id,n.position)=(o.project_id,o.transaction_id,o.position)
WHERE o.project_id='parity-bulk-red'
GROUP BY t.status,o.resolution,o.action ORDER BY t.status,o.resolution,o.action;

SELECT count(*) AS batch_drafts FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NOT NULL;

SELECT json_extract(payload,'$."$databaseId"') AS database_id,
       audit_event,json_extract(payload,'$.tag') AS tag,payload -> '$.count' AS counter,
       payload -> '$.wide' AS wide,payload -> '$.level' AS level
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
ORDER BY platform_outbox.id;
