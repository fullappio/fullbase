-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT database_id,id,
       json_extract(response,'$.descriptor.label') AS label,
       json_type(response,'$.descriptor.count') AS nested_count_type,
       response -> '$.descriptor.count' AS nested_count,
       json_type(response,'$.descriptor.deep.count') AS deep_count_type,
       response -> '$.descriptor.deep.count' AS deep_count,
       json_type(response,'$.metadata.count') AS metadata_count_type,
       response -> '$.metadata.count' AS metadata_count,
       response -> '$.metadata.deep.count' AS metadata_deep_count,
       response -> '$.tokens' AS tokens
FROM platform_data_records
WHERE project_id='parity-bulk-red' AND collection_id='operator-items'
ORDER BY database_id,id;

SELECT database_id,count(*) AS records,
       sum(id='nested-create') AS created_rows,
       sum(id='nested-operations-create') AS operations_created_rows,
       sum(id='nested-create-invalid') AS invalid_rows
FROM platform_data_records
WHERE project_id='parity-bulk-red' AND collection_id='operator-items'
GROUP BY database_id ORDER BY database_id;

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-bulk-red'
GROUP BY audit_event ORDER BY audit_event;

SELECT status,operations,failure,count(*) AS transactions
FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status,operations,failure ORDER BY status,operations;

SELECT status,action,validation_error,count(*) AS rows
FROM platform_transaction_operations o
JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
WHERE o.project_id='parity-bulk-red' AND t.status='failed'
GROUP BY status,action,validation_error;

SELECT (SELECT count(*) FROM platform_record_batch) AS staged_rows,
       (SELECT count(*) FROM platform_transaction_operator_fences) AS fences,
       (SELECT count(*) FROM platform_transaction_upsert_resolved_inputs) AS resolved_inputs,
       (SELECT count(*) FROM platform_transaction_views) AS views,
       (SELECT count(*) FROM platform_transaction_baselines) AS baselines,
       (SELECT count(*) FROM platform_transaction_operations o
         JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
         WHERE t.status='committed') AS committed_operations,
       (SELECT count(*) FROM platform_transaction_operations o
         JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
         WHERE t.status='failed') AS failed_operations;
