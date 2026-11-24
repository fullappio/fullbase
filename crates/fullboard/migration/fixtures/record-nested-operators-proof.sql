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

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-bulk-red'
GROUP BY audit_event ORDER BY audit_event;

SELECT status,operations,count(*) AS transactions
FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status,operations ORDER BY status,operations;

SELECT (SELECT count(*) FROM platform_record_batch) AS staged_rows,
       (SELECT count(*) FROM platform_transaction_operator_fences) AS fences,
       (SELECT count(*) FROM platform_transaction_upsert_resolved_inputs) AS resolved_inputs,
       (SELECT count(*) FROM platform_transaction_operations) AS operations;
