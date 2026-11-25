-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, database_id, collection_id, count(*) AS records,
       max(source_sequence) - min(source_sequence) + 1 AS sequence_span
FROM platform_data_records
WHERE project_id IN ('parity-bulk-red', 'parity-bulk-blue')
GROUP BY project_id, database_id, collection_id
ORDER BY project_id, database_id, collection_id;

SELECT o.project_id, o.event, o.audit_event,
       json_extract(o.payload, '$."$id"') AS id,
       json_extract(o.payload, '$."$permissions"') AS permissions,
       a.resource_version IS NOT NULL AS snapshot_present
FROM platform_outbox o
LEFT JOIN platform_realtime_acl a ON a.outbox_id = o.id
WHERE o.project_id IN ('parity-bulk-red', 'parity-bulk-blue')
ORDER BY o.id;

SELECT count(*) AS staged_rows FROM platform_record_batch;
