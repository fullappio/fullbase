-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,coalesce(source_sequence,rowid) AS source_sequence,
       json_extract(response,'$.tag') AS tag,json_extract(response,'$.embeddings') AS embeddings,
       json_extract(response,'$.metadata.phase') AS phase
FROM platform_data_records
WHERE collection_id='bulk-items' AND id LIKE 'upsert-%'
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions WHERE project_id='parity-bulk-red'
GROUP BY status ORDER BY status;

SELECT t.status,count(o.position) AS retained_operations,count(v.position) AS retained_views,
       sum(o.validation_error IS NOT NULL) AS invalid_operations
FROM platform_transactions t
LEFT JOIN platform_transaction_operations o ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_views v ON (o.project_id,o.transaction_id,o.position)=(v.project_id,v.transaction_id,v.position)
WHERE t.project_id='parity-bulk-red'
GROUP BY t.status ORDER BY t.status;

SELECT audit_event,count(*) AS events,count(transaction_token) AS transactional,
       count(DISTINCT transaction_token) AS emitting_transactions
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND json_extract(payload,'$."$id"') LIKE 'upsert-%'
GROUP BY audit_event ORDER BY audit_event;
