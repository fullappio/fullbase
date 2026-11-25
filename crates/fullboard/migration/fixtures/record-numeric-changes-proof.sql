-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,
       json_extract(response,'$.count') AS count,json_extract(response,'$.tag') AS tag,
       json_extract(response,'$.secondary') AS secondary
FROM platform_data_records
WHERE collection_id='numeric-items'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions WHERE project_id='parity-bulk-red'
GROUP BY status ORDER BY status;

SELECT count(*) AS retained_failed_operations,count(o.numeric_error) AS rejected_numeric_operations,
       count(b.position) AS baselines
FROM platform_transaction_operations o
JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_baselines b
  ON (b.project_id,b.transaction_id,b.position)=(o.project_id,o.transaction_id,o.position)
WHERE o.project_id='parity-bulk-red' AND o.collection_id='numeric-items' AND t.status='failed';

SELECT count(*) AS updates,count(transaction_token) AS transaction_updates,
       count(DISTINCT transaction_token) AS committing_transactions
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND audit_resource LIKE 'database/%/%/numeric-items/%/meter'
  AND audit_event IN ('document.update','row.update');
