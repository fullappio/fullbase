-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       response -> '$.count' AS counter,response -> '$.active' AS active,response -> '$.tokens' AS tokens
FROM platform_data_records
WHERE collection_id='operator-items'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status ORDER BY status;

SELECT o.resolution,o.action,o.operator_patch,count(*) AS rows
FROM platform_transaction_operations o
WHERE o.project_id='parity-bulk-red'
GROUP BY o.resolution,o.action,o.operator_patch
ORDER BY o.resolution,o.action,o.operator_patch;

SELECT count(*) AS private_transactions FROM platform_transactions WHERE operation_batch_token IS NOT NULL;
SELECT count(*) AS fenced_collections FROM platform_transaction_operator_fences;

SELECT json_extract(payload,'$."$databaseId"') AS database_id,audit_event,
       payload -> '$.count' AS counter,payload -> '$.tokens' AS tokens,
       payload -> '$.active' AS active,json_extract(payload,'$.tag') AS tag
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
ORDER BY id;
