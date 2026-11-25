-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,
       coalesce(json_extract(response,'$.phase'),json_extract(response,'$.metadata.phase')) AS phase,
       json_extract(response,'$.tag') AS tag,json_extract(response,'$.embeddings') AS embeddings
FROM platform_data_records
WHERE collection_id='bulk-items' AND id LIKE 'query-%'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions WHERE project_id='parity-bulk-red'
GROUP BY status ORDER BY status;

SELECT o.resolution,o.action,count(*) AS journal_rows,count(b.position) AS baselines
FROM platform_transaction_operations o JOIN platform_transactions t
  ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_baselines b
  ON (b.project_id,b.transaction_id,b.position)=(o.project_id,o.transaction_id,o.position)
WHERE o.project_id='parity-bulk-red'
GROUP BY o.resolution,o.action ORDER BY o.resolution,o.action;

SELECT database_id,action,count(*) AS events
FROM (
  SELECT json_extract(payload,'$."$databaseId"') AS database_id,
         substr(audit_event,instr(audit_event,'.')+1) AS action
  FROM platform_outbox
  WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
)
GROUP BY database_id,action ORDER BY database_id,action;

SELECT json_extract(payload,'$."$id"') AS id,audit_event,
       json_extract(payload,'$.phase') AS phase,json_extract(payload,'$.tag') AS tag
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
  AND json_extract(payload,'$."$databaseId"')='bulk-legacy'
ORDER BY platform_outbox.id;
