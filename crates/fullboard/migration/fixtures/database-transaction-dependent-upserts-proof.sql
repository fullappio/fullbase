-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,source_sequence,
       coalesce(json_extract(response,'$.phase'),json_extract(response,'$.metadata.phase')) AS phase,
       json_extract(response,'$.tag') AS tag,json_extract(response,'$.embeddings') AS embeddings,
       json_extract(response,'$."$permissions"') AS permissions
FROM platform_data_records
WHERE collection_id='bulk-items' AND id IN ('query-b','query-c')
ORDER BY project_id,database_id,id;

SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status ORDER BY status;

SELECT 'operations' AS journal,count(*) AS pending FROM platform_transaction_operations WHERE project_id='parity-bulk-red'
UNION ALL
SELECT 'upsert_specs',count(*) FROM platform_transaction_upsert_specs WHERE project_id='parity-bulk-red'
UNION ALL
SELECT 'batch_drafts',count(*) FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NOT NULL;

SELECT json_extract(payload,'$."$databaseId"') AS database_id,json_extract(payload,'$."$id"') AS record_id,
       audit_event,coalesce(json_extract(payload,'$.phase'),json_extract(payload,'$.metadata.phase')) AS phase,
       json_extract(payload,'$.tag') AS tag,json_extract(payload,'$.embeddings') AS embeddings,
       json_extract(payload,'$."$permissions"') AS permissions
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
ORDER BY transaction_token,platform_outbox.id;
