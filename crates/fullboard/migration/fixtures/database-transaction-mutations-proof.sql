-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT coalesce(database_type,'legacy') AS family,status,operations,failure
FROM platform_transactions WHERE project_id='parity-bulk-red'
ORDER BY family,operations,status;

SELECT o.database_id,o.record_id,o.position,o.action,b.position IS NOT NULL AS baseline_present
FROM platform_transaction_operations o LEFT JOIN platform_transaction_baselines b
  ON (b.project_id,b.transaction_id,b.position)=(o.project_id,o.transaction_id,o.position)
WHERE o.project_id='parity-bulk-red' ORDER BY o.position;

SELECT project_id,database_id,id,source_sequence,json_extract(response,'$.tag') AS tag,
       json_extract(response,'$.title') AS title,json_extract(response,'$.metadata.group') AS metadata_group
FROM platform_data_records WHERE project_id IN ('parity-bulk-red','parity-bulk-blue')
ORDER BY project_id,database_id,id;

SELECT o.event,o.transaction_position,json_extract(o.payload,'$."$id"') AS id,
       json_extract(o.payload,'$.title') AS title,
       a.resource_version IS NOT NULL AS acl_snapshot
FROM platform_outbox o LEFT JOIN platform_realtime_acl a ON a.outbox_id=o.id
WHERE o.project_id='parity-bulk-red' ORDER BY o.id;
