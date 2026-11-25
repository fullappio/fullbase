-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT database_id,count(*) AS records,
       count(DISTINCT source_sequence) AS unique_sequences,
       sum(CASE WHEN id='bulk-create-a' THEN 1 ELSE 0 END) AS edited_records
FROM platform_data_records
WHERE project_id='parity-bulk-red' AND collection_id='bulk-items'
GROUP BY database_id ORDER BY database_id;

SELECT status,count(*) AS transactions,sum(operations) AS logical_operations
FROM platform_transactions WHERE project_id='parity-bulk-red'
GROUP BY status ORDER BY status;

SELECT count(*) AS kept_rows,sum(o.bulk_create) AS grouped_rows,count(DISTINCT o.transaction_id) AS failed_groups,
       sum(o.validation_error IS NOT NULL) AS invalid_rows
FROM platform_transaction_operations o
JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
WHERE o.project_id='parity-bulk-red' AND t.status='failed';

SELECT substr(audit_event,instr(audit_event,'.')+1) AS action,count(*) AS events,
       count(transaction_token) AS transaction_events,count(a.outbox_id) AS audience_snapshots
FROM platform_outbox e LEFT JOIN platform_realtime_acl a ON a.outbox_id=e.id
WHERE e.project_id='parity-bulk-red' AND transaction_token IS NOT NULL
GROUP BY action ORDER BY action;

SELECT e.transaction_position,e.audit_event,json_extract(e.payload,'$."$id"') AS id,
       json_extract(e.payload,'$.tag') AS tag
FROM platform_outbox e
WHERE e.project_id='parity-bulk-red' AND e.transaction_token IS NOT NULL
  AND e.event LIKE 'databases.bulk-legacy.collections.bulk-items.documents.bulk-create-_.%'
ORDER BY e.id;
