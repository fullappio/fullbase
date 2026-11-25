-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT id,json_extract(response,'$.count') AS counter,
       json_extract(response,'$.tokens') AS tokens
FROM platform_data_records
WHERE project_id='parity-bulk-red' AND database_id='bulk-tables' AND collection_id='operator-items'
ORDER BY id;

SELECT status,operations,count(*) AS transactions
FROM platform_transactions
WHERE project_id='parity-bulk-red' AND operation_batch_token IS NULL
GROUP BY status,operations ORDER BY status,operations;

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-bulk-red' AND transaction_token IS NOT NULL
GROUP BY audit_event ORDER BY audit_event;

SELECT (SELECT count(*) FROM platform_transactions WHERE operation_batch_token IS NOT NULL) AS drafts,
       (SELECT count(*) FROM platform_transaction_operator_fences) AS fences,
       (SELECT count(*) FROM platform_transaction_upsert_resolved_inputs) AS resolved_inputs;
